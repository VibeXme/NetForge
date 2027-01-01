//! HTTP/1.1 over connections that are tied to one adapter.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper::client::conn::http1::{SendRequest, handshake};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use multi_nic::{Adapter, AdapterSource};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, pki_types::ServerName};
use url::{Host, Url};

use crate::{Error, Result};

const CONNECT: Duration = Duration::from_secs(10);
const ANSWER: Duration = Duration::from_secs(30);
const AGENT: &str = concat!("NetForge/", env!("CARGO_PKG_VERSION"));

pub fn tls() -> Result<TlsConnector> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_platform_verifier())
        .map_err(|e| Error::Network(e.to_string()))?
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// What every request of one download has in common.
pub struct Target {
    pub original: Url,
    pub headers: Vec<(String, String)>,
    /// Where redirects led, so that not every request has to follow them again.
    pub resolved: Mutex<Url>,
}

impl Target {
    pub fn new(original: Url, headers: Vec<(String, String)>) -> Self {
        Target { resolved: Mutex::new(original.clone()), original, headers }
    }
}

type Sender = SendRequest<Empty<Bytes>>;

/// One connection at a time, reused while the server stays the same.
pub struct Client {
    pub source: Arc<dyn AdapterSource>,
    pub tls: TlsConnector,
    pub adapter: Adapter,
    open: Option<(url::Origin, Sender)>,
}

fn net(e: impl std::fmt::Display) -> Error {
    Error::Network(e.to_string())
}

impl Client {
    pub fn new(source: Arc<dyn AdapterSource>, tls: TlsConnector, adapter: Adapter) -> Self {
        Client { source, tls, adapter, open: None }
    }

    async fn dial(&self, url: &Url) -> Result<Sender> {
        let port = url.port_or_known_default().ok_or_else(|| net("the link has no port"))?;
        let host = url.host().ok_or_else(|| net("the link has no server name"))?;
        let addresses: Vec<_> = match &host {
            Host::Domain(d) => timeout(CONNECT, tokio::net::lookup_host((*d, port))).await.map_err(net)?.map_err(net)?.collect(),
            Host::Ipv4(ip) => vec![(*ip, port).into()],
            Host::Ipv6(ip) => vec![(*ip, port).into()],
        };
        let mut last = net("the server has no address this adapter can reach");
        for to in addresses.into_iter().filter(|a| if a.is_ipv4() { !self.adapter.ipv4.is_empty() } else { !self.adapter.ipv6.is_empty() }).take(4) {
            let tcp = match timeout(CONNECT, multi_nic::connect(&*self.source, &self.adapter, to)).await {
                Ok(Ok(tcp)) => tcp,
                Ok(Err(e)) => { last = net(e); continue }
                Err(_) => { last = net("the server didn't answer"); continue }
            };
            let _ = tcp.set_nodelay(true);
            if url.scheme() == "https" {
                let name = match &host {
                    Host::Domain(d) => ServerName::try_from(d.to_string()).map_err(net)?,
                    Host::Ipv4(ip) => ServerName::IpAddress(std::net::IpAddr::V4(*ip).into()),
                    Host::Ipv6(ip) => ServerName::IpAddress(std::net::IpAddr::V6(*ip).into()),
                };
                let stream = timeout(CONNECT, self.tls.connect(name, tcp)).await.map_err(net)?.map_err(net)?;
                return shake(stream).await;
            }
            return shake(tcp).await;
        }
        Err(last)
    }

    async fn send(&mut self, url: &Url, headers: HeaderMap) -> Result<Response<Incoming>> {
        let build = || {
            let mut r = Request::builder().uri(&url[url::Position::BeforePath..url::Position::AfterQuery]).body(Empty::new()).map_err(net)?;
            *r.headers_mut() = headers.clone();
            Ok::<_, Error>(r)
        };
        if let Some((origin, mut sender)) = self.open.take() {
            // The server may have closed it meanwhile; then a new one is opened below.
            if origin == url.origin() && sender.ready().await.is_ok()
                && let Ok(Ok(r)) = timeout(ANSWER, sender.send_request(build()?)).await {
                    self.open = Some((origin, sender));
                    return Ok(r);
                }
        }
        let mut sender = self.dial(url).await?;
        let r = timeout(ANSWER, sender.send_request(build()?)).await.map_err(|_| net("the server didn't answer"))?.map_err(net)?;
        self.open = Some((url.origin(), sender));
        Ok(r)
    }

    /// Follows redirects and returns the final answer, whatever its status.
    pub async fn get(&mut self, target: &Target, extra: &[(HeaderName, String)]) -> Result<Response<Incoming>> {
        let mut url = target.resolved.lock().unwrap().clone();
        for _ in 0..10 {
            let response = self.send(&url, headers(target, &url, extra)?).await?;
            let status = response.status();
            let next = response.headers().get(header::LOCATION).filter(|_| status.is_redirection());
            let Some(next) = next else {
                // A temporary link may have expired, so the next try starts from the original.
                *target.resolved.lock().unwrap() = if status.is_success() { url } else { target.original.clone() };
                return Ok(response);
            };
            url = next.to_str().ok().and_then(|n| url.join(n).ok()).ok_or_else(|| net("the server sent a broken redirect"))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(net("the server redirected to something that isn't a web address"));
            }
        }
        Err(net("the server keeps redirecting"))
    }
}

async fn shake<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(stream: S) -> Result<Sender> {
    let (sender, connection) = handshake(TokioIo::new(stream)).await.map_err(net)?;
    tokio::spawn(connection);
    Ok(sender)
}

fn headers(target: &Target, url: &Url, extra: &[(HeaderName, String)]) -> Result<HeaderMap> {
    let mut out = HeaderMap::new();
    let host = url.host_str().unwrap_or_default();
    let host = url.port().map_or(host.to_owned(), |p| format!("{host}:{p}"));
    out.insert(header::HOST, HeaderValue::from_str(&host).map_err(net)?);
    out.insert(header::USER_AGENT, HeaderValue::from_static(AGENT));
    // A compressed answer would not match the file's byte positions.
    out.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    for (name, value) in &target.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(net)?;
        // These say who the user is, so they stay with the site they were given for.
        let secret = [header::COOKIE, header::AUTHORIZATION, header::PROXY_AUTHORIZATION].contains(&name);
        let ours = [header::HOST, header::RANGE, header::IF_RANGE, header::ACCEPT_ENCODING, header::CONNECTION, header::CONTENT_LENGTH, header::TRANSFER_ENCODING].contains(&name);
        if !ours && !(secret && url.origin() != target.original.origin()) {
            out.insert(name, HeaderValue::from_str(value).map_err(net)?);
        }
    }
    for (name, value) in extra {
        out.insert(name.clone(), HeaderValue::from_str(value).map_err(net)?);
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    pub size: Option<u64>,
    pub ranges: bool,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub disposition: Option<String>,
    pub kind: Option<String>,
}

/// Asks for one byte, as many servers answer HEAD wrongly.
pub async fn probe(client: &mut Client, target: &Target) -> Result<Probe> {
    let r = client.get(target, &[(header::RANGE, "bytes=0-0".into())]).await?;
    let text = |h: HeaderName| r.headers().get(h).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let range = content_range(r.headers());
    let (size, ranges) = match r.status() {
        StatusCode::PARTIAL_CONTENT => match range {
            Some((Some(0), Some(total))) => (Some(total), true),
            _ => (None, false),
        },
        // An empty file has no first byte.
        StatusCode::RANGE_NOT_SATISFIABLE if range == Some((None, Some(0))) => (Some(0), true),
        s if s.is_success() => (text(header::CONTENT_LENGTH).and_then(|l| l.parse().ok()), false),
        s => return Err(Error::Status(s.as_u16())),
    };
    Ok(Probe { size, ranges, etag: text(header::ETAG), modified: text(header::LAST_MODIFIED), disposition: text(header::CONTENT_DISPOSITION), kind: text(header::CONTENT_TYPE) })
}

/// First byte and total size out of `bytes 0-9/100` or `bytes */100`.
fn content_range(h: &HeaderMap) -> Option<(Option<u64>, Option<u64>)> {
    let (range, total) = h.get(header::CONTENT_RANGE)?.to_str().ok()?.strip_prefix("bytes ")?.split_once('/')?;
    Some((range.split_once('-').and_then(|(from, _)| from.trim().parse().ok()), total.trim().parse().ok()))
}

/// Opens `from..to`, and fails with `Changed` if the file isn't the one that was probed.
pub async fn range(client: &mut Client, target: &Target, file: &Probe, from: u64, to: u64) -> Result<Response<Incoming>> {
    let mut extra = vec![(header::RANGE, format!("bytes={from}-{}", to - 1))];
    // A weak ETag can't be used here.
    let strong = file.etag.as_ref().filter(|e| !e.starts_with("W/"));
    if let Some(v) = strong.or(file.modified.as_ref()) {
        extra.push((header::IF_RANGE, v.clone()));
    }
    let r = client.get(target, &extra).await?;
    match r.status() {
        StatusCode::PARTIAL_CONTENT => {
            let same_tag = match (&file.etag, r.headers().get(header::ETAG)) {
                (Some(old), Some(new)) => old.as_bytes() == new.as_bytes(),
                _ => true,
            };
            let (start, total) = content_range(r.headers()).unwrap_or((None, None));
            if !same_tag || total.is_some_and(|t| Some(t) != file.size) {
                return Err(Error::Changed);
            }
            if start != Some(from) {
                return Err(net("the server sent the wrong part of the file"));
            }
            Ok(r)
        }
        StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE => Err(Error::Changed),
        s => Err(Error::Status(s.as_u16())),
    }
}

/// Opens the whole file, for servers without range support.
pub async fn whole(client: &mut Client, target: &Target) -> Result<Response<Incoming>> {
    let r = client.get(target, &[]).await?;
    if r.status() == StatusCode::OK { Ok(r) } else { Err(Error::Status(r.status().as_u16())) }
}
