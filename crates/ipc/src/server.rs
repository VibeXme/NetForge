//! The app's side of the link.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{CHROMIUM_ID, proof};

/// A link, with what the browser would send along.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Offer {
    pub url: String,
    pub filename: Option<String>,
    pub size: Option<u64>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    /// As in a `Cookie` header, for the host of `url` only.
    pub cookies: Option<String>,
    /// For pages and streams, as `inspect` listed it.
    pub quality: Option<Value>,
    pub title: Option<String>,
    /// For files that belong together.
    pub folder: Option<String>,
    /// The browser has started this download itself, and goes on with it if the app says no.
    pub takeover: bool,
}

impl Offer {
    pub fn headers(&self) -> Vec<(String, String)> {
        let all = [("cookie", &self.cookies), ("referer", &self.referer), ("user-agent", &self.user_agent)];
        all.into_iter().filter_map(|(k, v)| Some((k.to_owned(), v.clone().filter(|v| !v.is_empty())?))).collect()
    }

    /// Line breaks would add headers of their own.
    fn is_clean(&self) -> bool {
        self.headers().iter().all(|(_, v)| !v.chars().any(char::is_control))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Status,
    Inspect(Offer),
    Add(Offer),
}

pub type Reply = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
/// Gets each authenticated call, and the browser's User-Agent.
pub type Handler = Arc<dyn Fn(Call, String) -> Reply + Send + Sync>;

const MOST: usize = 256 * 1024;

pub async fn serve(listener: TcpListener, token: String, handler: Handler) {
    let port = listener.local_addr().map_or(0, |a| a.port());
    let token: Arc<str> = token.into();
    loop {
        let Ok((tcp, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (token, handler) = (token.clone(), handler.clone());
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |r| {
                let (token, handler) = (token.clone(), handler.clone());
                async move {
                    let (status, body) = match answer(r, port, &token, &handler).await {
                        Ok(body) => (StatusCode::OK, body),
                        Err((status, why)) => (status, json!({ "error": why }).to_string()),
                    };
                    // No CORS headers, so that a web page can never read an answer.
                    let r = Response::builder().status(status).header(header::CONTENT_TYPE, "application/json").header(header::CACHE_CONTROL, "no-store");
                    Ok::<_, Infallible>(r.body(Full::new(Bytes::from(body))).unwrap())
                }
            });
            let mut http = hyper::server::conn::http1::Builder::new();
            let _ = http.timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10)).serve_connection(TokioIo::new(tcp), service).await;
        });
    }
}

type Refusal = (StatusCode, String);

fn no(status: StatusCode, why: &str) -> Refusal {
    (status, why.into())
}

/// Comparing proofs takes the same time however much of a guess is right.
fn same(a: &str, b: &str) -> bool {
    proof(a, "") == proof(b, "")
}

/// Keeps web pages out, also those that made their own domain point to this PC.
fn from_us(h: &HeaderMap, port: u16) -> bool {
    let text = |k| h.get(k).map(|v| v.to_str().unwrap_or("?"));
    let origin = match text(header::ORIGIN) {
        // Firefox gives each installation an origin of its own.
        Some(o) => o.strip_prefix("chrome-extension://") == Some(CHROMIUM_ID) || o.starts_with("moz-extension://"),
        None => true,
    };
    origin && text(header::HOST) == Some(&format!("127.0.0.1:{port}"))
}

async fn answer(r: Request<Incoming>, port: u16, token: &str, handler: &Handler) -> Result<String, Refusal> {
    if !from_us(r.headers(), port) {
        return Err(no(StatusCode::FORBIDDEN, "not for web pages"));
    }
    if r.method() == Method::GET && r.uri().path() == "/v1/hello" {
        return Ok(proof(token, r.uri().query().unwrap_or_default()));
    }
    let text = |k| r.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    if !text(header::AUTHORIZATION).strip_prefix("Bearer ").is_some_and(|t| same(t, token)) {
        return Err(no(StatusCode::UNAUTHORIZED, "wrong token"));
    }
    let agent = text(header::USER_AGENT);
    let (method, path) = (r.method().clone(), r.uri().path().to_owned());
    let call = match (method, path.as_str()) {
        (Method::GET, "/v1/status") => Call::Status,
        (Method::POST, "/v1/inspect" | "/v1/downloads") => {
            let body = tokio::time::timeout(Duration::from_secs(10), Limited::new(r.into_body(), MOST).collect());
            let body = body.await.ok().and_then(Result::ok).ok_or_else(|| no(StatusCode::PAYLOAD_TOO_LARGE, "too long"))?;
            let offer: Offer = serde_json::from_slice(&body.to_bytes()).map_err(|e| no(StatusCode::BAD_REQUEST, &e.to_string()))?;
            if !offer.is_clean() {
                return Err(no(StatusCode::BAD_REQUEST, "a header has a line break in it"));
            }
            if path == "/v1/inspect" { Call::Inspect(offer) } else { Call::Add(offer) }
        }
        _ => return Err(no(StatusCode::NOT_FOUND, "no such address")),
    };
    handler(call, agent).await.map(|v| v.to_string()).map_err(|why| (StatusCode::UNPROCESSABLE_ENTITY, why))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::Bridge;

    async fn ask(port: u16, head: &str, body: &str) -> String {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let text = format!("{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", head.replace("PORT", &port.to_string()), body.len());
        // A refusal can come before all of a long body is sent.
        let _ = s.write_all(text.as_bytes()).await;
        let mut out = vec![];
        let _ = s.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lets_only_the_extension_in() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::open(dir.path(), port).unwrap();
        assert_eq!(Bridge::open(dir.path(), port).unwrap().token, b.token, "the token changed");
        let calls = Arc::new(Mutex::new(vec![]));
        let seen = calls.clone();
        let handler: Handler = Arc::new(move |c, _| {
            seen.lock().unwrap().push(c);
            Box::pin(async { Ok(json!({ "id": 7 })) })
        });
        tokio::spawn(serve(listener, b.token.clone(), handler));

        let t = &b.token;
        let get = |extra: &str| format!("GET /v1/status HTTP/1.1\r\n{extra}");
        for (head, want) in [
            (get(&format!("Host: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}")), 200),
            (get(&format!("Host: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}\r\nOrigin: chrome-extension://{CHROMIUM_ID}")), 200),
            (get(&format!("Host: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}\r\nOrigin: https://evil.test")), 403),
            (get(&format!("Host: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}\r\nOrigin: chrome-extension://abcdefghijklmnopabcdefghijklmnop")), 403),
            (get(&format!("Host: evil.test:PORT\r\nAuthorization: Bearer {t}")), 403),
            (get("Host: 127.0.0.1:PORT"), 401),
            (get(&format!("Host: 127.0.0.1:PORT\r\nAuthorization: Bearer {}", "0".repeat(64))), 401),
            (format!("GET /x HTTP/1.1\r\nHost: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}"), 404),
        ] {
            let r = ask(port, &head, "").await;
            assert!(r.starts_with(&format!("HTTP/1.1 {want} ")), "{head}\n{r}");
            assert!(!r.to_ascii_lowercase().contains("access-control"));
        }
        assert_eq!(calls.lock().unwrap().len(), 2);

        let post = format!("POST /v1/downloads HTTP/1.1\r\nHost: 127.0.0.1:PORT\r\nAuthorization: Bearer {t}");
        assert!(ask(port, &post, r#"{"url":"http://x/","cookies":"a=1","userAgent":"U"}"#).await.ends_with(r#"{"id":7}"#));
        let Some(Call::Add(offer)) = calls.lock().unwrap().pop() else { panic!() };
        assert_eq!(offer.headers(), [("cookie".into(), "a=1".into()), ("user-agent".into(), "U".into())]);
        assert!(ask(port, &post, r#"{"url":"http://x/","cookies":"a=1\r\nX: y"}"#).await.contains(" 400 "));
        assert!(ask(port, &post, &" ".repeat(MOST + 1)).await.contains(" 413 "));

        let alive = |b: Bridge| tokio::task::spawn_blocking(move || b.is_alive());
        assert!(alive(b.clone()).await.unwrap());
        assert!(!alive(Bridge { token: "1".repeat(64), ..b }).await.unwrap(), "believed a stranger");
    }
}
