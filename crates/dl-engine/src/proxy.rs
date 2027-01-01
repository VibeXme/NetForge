//! A private proxy that ties a helper program, such as yt-dlp, to one adapter.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use multi_nic::{Adapter, AdapterSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::limit::{self, Limiter};

/// Stops, with all its connections, when dropped.
pub struct Proxy {
    pub url: String,
    pub received: Arc<AtomicU64>,
    _task: JoinSet<()>,
}

struct Shared {
    source: Arc<dyn AdapterSource>,
    adapter: Adapter,
    limits: Vec<Arc<Limiter>>,
    received: Arc<AtomicU64>,
    /// Keeps other programs on this PC from using the proxy.
    login: String,
}

impl Proxy {
    pub async fn start(source: Arc<dyn AdapterSource>, adapter: Adapter, limits: Vec<Arc<Limiter>>) -> io::Result<Self> {
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(io::Error::other)?;
        let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://netforge:{key}@{}", listener.local_addr()?);
        let received = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(Shared { source, adapter, limits, received: received.clone(), login: format!("basic {}", base64(format!("netforge:{key}").as_bytes())) });
        let mut task = JoinSet::new();
        task.spawn(async move {
            let mut open = JoinSet::new();
            loop {
                tokio::select! {
                    Ok((client, _)) = listener.accept() => { open.spawn(serve(client, shared.clone())); }
                    Some(_) = open.join_next() => {}
                }
            }
        });
        Ok(Proxy { url, received, _task: task })
    }
}

fn base64(data: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { SET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

async fn serve(mut client: TcpStream, s: Arc<Shared>) -> io::Result<()> {
    let head = timeout(Duration::from_secs(10), read_head(&mut client)).await??;
    let mut lines = head.split("\r\n");
    let first: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let fields: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    let login = fields.iter().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization")).map(|(_, v)| v.trim());
    // The scheme's case is free, the key's isn't.
    let known = login.is_some_and(|l| l.split_once(' ').is_some_and(|(k, v)| k.eq_ignore_ascii_case("basic") && s.login[6..] == *v.trim()));
    if !known {
        return client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    }
    let [method, target, _] = first[..] else { return refuse(&mut client).await };
    let (to, opening) = if method == "CONNECT" {
        (target.to_owned(), None)
    } else {
        // Plain HTTP: pass the request on without what was meant for the proxy, one per connection.
        let Ok(url) = url::Url::parse(target) else { return refuse(&mut client).await };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else { return refuse(&mut client).await };
        let mut text = format!("{method} {} HTTP/1.1\r\nConnection: close\r\n", &url[url::Position::BeforePath..url::Position::AfterQuery]);
        for l in &fields {
            let key = l.split(':').next().unwrap_or_default().to_ascii_lowercase();
            if !key.starts_with("proxy-") && key != "connection" {
                text.push_str(l);
                text.push_str("\r\n");
            }
        }
        (format!("{host}:{port}"), Some(text + "\r\n"))
    };
    let Some(mut server) = dial(&s, &to).await else { return refuse(&mut client).await };
    match opening {
        Some(text) => {
            server.write_all(text.as_bytes()).await?;
            only_once(&mut server, &mut client).await?;
        }
        None => client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?,
    }
    let (mut from_client, mut to_client) = client.split();
    let (mut from_server, mut to_server) = server.split();
    let up = async {
        tokio::io::copy(&mut from_client, &mut to_server).await?;
        to_server.shutdown().await
    };
    let down = async {
        let mut block = vec![0; 64 * 1024];
        loop {
            let n = from_server.read(&mut block).await?;
            if n == 0 {
                return to_client.shutdown().await;
            }
            s.received.fetch_add(n as u64, Ordering::Relaxed);
            limit::pass(&s.limits, n as u64).await;
            to_client.write_all(&block[..n]).await?;
        }
    };
    tokio::try_join!(up, down).map(|_| ())
}

/// Passes on the head of the answer, and says that this connection ends after it. Otherwise the
/// program would send its next request here, and the server would get it unchanged, login and all.
async fn only_once(server: &mut TcpStream, client: &mut TcpStream) -> io::Result<()> {
    loop {
        let head = read_head(server).await?;
        let (first, rest) = head.split_once("\r\n").unwrap_or((&head, ""));
        let mut out = format!("{first}\r\n");
        for l in rest.split("\r\n").filter(|l| !l.is_empty()) {
            let key = l.split(':').next().unwrap_or_default().to_ascii_lowercase();
            if key != "connection" && key != "keep-alive" {
                out.push_str(l);
                out.push_str("\r\n");
            }
        }
        // "100 Continue" and its kind come before the real answer.
        let early = first.split(' ').nth(1).is_some_and(|s| s.starts_with('1'));
        out.push_str(if early { "\r\n" } else { "Connection: close\r\n\r\n" });
        client.write_all(out.as_bytes()).await?;
        if !early {
            return Ok(());
        }
    }
}

async fn refuse(client: &mut TcpStream) -> io::Result<()> {
    client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await
}

async fn read_head(from: &mut TcpStream) -> io::Result<String> {
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 64 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        head.push(from.read_u8().await?);
    }
    Ok(String::from_utf8_lossy(&head).into_owned())
}

async fn dial(s: &Shared, to: &str) -> Option<TcpStream> {
    let usable = |a: &SocketAddr| if a.is_ipv4() { !s.adapter.ipv4.is_empty() } else { !s.adapter.ipv6.is_empty() };
    for at in tokio::net::lookup_host(to).await.ok()?.filter(usable).take(4) {
        if let Ok(Ok(c)) = timeout(Duration::from_secs(10), multi_nic::connect(&*s.source, &s.adapter, at)).await {
            return Some(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(["", "a", "ab", "abc", "abcd"].map(|s| base64(s.as_bytes())), ["", "YQ==", "YWI=", "YWJj", "YWJjZA=="]);
    }
}
