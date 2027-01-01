//! Torrents, magnet links and FTP, through aria2 as a separate program.

use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::media::Group;
use crate::{Error, Result, disk};

fn fail(e: impl std::fmt::Display) -> Error {
    Error::Media(e.to_string())
}

#[derive(Debug, Default, PartialEq)]
pub struct Status {
    pub gid: String,
    pub done: u64,
    /// None until the torrent's contents or the file's length are known.
    pub total: Option<u64>,
    /// Somebody else's computers send it, not a server.
    pub torrent: bool,
    /// What aria2 wrote, once all of it is there.
    pub finished: Option<PathBuf>,
}

/// Ends with everything it does when dropped. What it has loaded stays and is continued next time.
pub struct Aria {
    child: Child,
    _group: Group,
    port: u16,
    secret: String,
    data: PathBuf,
}

impl Aria {
    /// Loads `torrent`, or else `link`, into `data`. `dir` gets the files that only aria2 needs.
    pub async fn start(tools: &Path, dir: &Path, data: &Path, torrent: Option<&Path>, link: &str, ip: IpAddr) -> Result<Aria> {
        let exe = tools.join("aria2c.exe");
        if !exe.exists() {
            return Err(fail("aria2 is missing. Run scripts\\fetch-tools.ps1"));
        }
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(fail)?;
        let secret = format!("{:032x}", u128::from_le_bytes(key));
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map_err(fail)?.port();
        // Links can hold a password, so they and the key go into files: other users can see the arguments.
        let (conf, links) = (dir.join("aria2.conf"), dir.join("links.txt"));
        std::fs::write(&conf, format!("rpc-secret={secret}\n")).map_err(disk)?;
        let mut c = Command::new(exe);
        c.arg(joined("--conf-path=", &conf)).arg(joined("--dir=", data)).arg(joined("--dht-file-path=", &std::env::temp_dir().join("netforge-dht.dat")));
        c.args(["--enable-rpc=true", "--rpc-listen-all=false", "--quiet=true", "--enable-dht6=false", "--file-allocation=none"]);
        c.args(["--continue=true", "--allow-overwrite=true", "--auto-save-interval=5", "--max-tries=5", "--retry-wait=2", "--connect-timeout=15"]);
        // shortcut: gives back at most 1 MB/s and stops at the end, as a full upload slows everything else; make it a setting when somebody wants to seed.
        c.args(["--seed-time=0", "--max-overall-upload-limit=1M", "--split=4", "--max-connection-per-server=4", "--min-split-size=4M"]);
        c.arg(format!("--rpc-listen-port={port}")).arg(format!("--interface={ip}"));
        if ip.is_ipv4() {
            // Otherwise it first tries addresses that it can't reach from here, and may give up.
            c.arg("--disable-ipv6=true");
        }
        if let Some(t) = torrent {
            c.arg(joined("--torrent-file=", t));
        } else {
            std::fs::write(&links, format!("{link}\n")).map_err(disk)?;
            c.arg(joined("--input-file=", &links));
        }
        for name in ["http_proxy", "https_proxy", "ftp_proxy", "all_proxy", "no_proxy"] {
            c.env_remove(name);
        }
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let child = c.spawn().map_err(fail)?;
        let group = Group::around(&child)?;
        let mut aria = Aria { child, _group: group, port, secret, data: data.into() };
        for _ in 0..50 {
            if aria.call("aria2.getVersion", vec![]).await.is_ok() {
                return Ok(aria);
            }
            if aria.child.try_wait().map_err(fail)?.is_some() {
                return Err(fail("this torrent or link can't be read"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(fail("aria2 doesn't answer"))
    }

    async fn call(&self, method: &str, mut params: Vec<Value>) -> Result<Value> {
        params.insert(0, json!(format!("token:{}", self.secret)));
        let body = json!({ "jsonrpc": "2.0", "id": "1", "method": method, "params": params }).to_string();
        let ask = async {
            let mut s = TcpStream::connect(("127.0.0.1", self.port)).await?;
            let head = format!("POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            s.write_all(&[head.as_bytes(), body.as_bytes()].concat()).await?;
            let mut out = vec![];
            s.read_to_end(&mut out).await?;
            Ok::<_, std::io::Error>(out)
        };
        let out = timeout(Duration::from_secs(5), ask).await.map_err(fail)?.map_err(fail)?;
        let at = out.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| fail("aria2 gave no answer"))?;
        let mut v: Value = serde_json::from_slice(&out[at + 4..]).map_err(fail)?;
        match v["error"]["message"].as_str() {
            Some(e) => Err(fail(e)),
            None => Ok(v["result"].take()),
        }
    }

    /// Bytes per second; 0 means no cap.
    pub async fn limit(&self, rate: u64) -> Result<()> {
        self.call("aria2.changeGlobalOption", vec![json!({ "max-overall-download-limit": rate.to_string() })]).await.map(|_| ())
    }

    /// None in the moment between a magnet link's description and its contents.
    pub async fn status(&self) -> Result<Option<Status>> {
        let keys = json!(["gid", "status", "totalLength", "completedLength", "followedBy", "errorMessage", "bittorrent", "files"]);
        let active = self.call("aria2.tellActive", vec![keys.clone()]).await?;
        let stopped = self.call("aria2.tellStopped", vec![json!(0), json!(100), keys]).await?;
        read(&active, &stopped, &self.data)
    }
}

/// Whether Windows refuses at once to send anything out from this address, as with a VPN that blocks the rest.
pub async fn is_cut_off(ip: IpAddr) -> bool {
    use std::io::ErrorKind::{HostUnreachable, NetworkUnreachable};
    let to = if ip.is_ipv4() { "1.1.1.1:443" } else { "[2606:4700:4700::1111]:443" };
    let ask = async {
        let socket = if ip.is_ipv4() { tokio::net::TcpSocket::new_v4() } else { tokio::net::TcpSocket::new_v6() }?;
        socket.bind((ip, 0).into())?;
        socket.connect(to.parse().unwrap()).await
    };
    matches!(timeout(Duration::from_secs(3), ask).await, Ok(Err(e)) if matches!(e.kind(), HostUnreachable | NetworkUnreachable))
}

fn joined(option: &str, path: &Path) -> std::ffi::OsString {
    let mut all = std::ffi::OsString::from(option);
    all.push(path);
    all
}

fn read(active: &Value, stopped: &Value, data: &Path) -> Result<Option<Status>> {
    let none = vec![];
    let list = |v: &'_ Value| v.as_array().cloned().unwrap_or_default();
    if let Some(bad) = list(stopped).iter().find(|d| d["status"] == "error") {
        return Err(fail(bad["errorMessage"].as_str().filter(|m| !m.is_empty()).unwrap_or("the download failed")));
    }
    let done = list(stopped).into_iter().find(|d| d["status"] == "complete" && d["followedBy"].as_array().unwrap_or(&none).is_empty());
    let complete = done.is_some();
    let Some(d) = list(active).into_iter().next().or(done) else { return Ok(None) };
    let complete = complete && d["status"] == "complete";
    let number = |k: &str| d[k].as_str().and_then(|n| n.parse().ok()).unwrap_or(0);
    let finished = if complete { Some(top(Path::new(d["files"][0]["path"].as_str().unwrap_or_default()), data)?) } else { None };
    Ok(Some(Status {
        gid: d["gid"].as_str().unwrap_or_default().into(),
        done: number("completedLength"),
        total: Some(number("totalLength")).filter(|t| *t > 0),
        torrent: d["bittorrent"].is_object(),
        finished,
    }))
}

/// The file, or the folder around all files. Only something inside `data` counts.
fn top(file: &Path, data: &Path) -> Result<PathBuf> {
    match file.strip_prefix(data).ok().and_then(|p| p.components().next()) {
        Some(Component::Normal(first)) => Ok(data.join(first)),
        _ => Err(fail("aria2 finished without a file")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_aria2_says() {
        let data = Path::new("/d/data");
        let meta = json!({ "gid": "1", "status": "complete", "followedBy": ["2"], "files": [{ "path": "[METADATA]x" }] });
        let real = |status: &str| json!({ "gid": "2", "status": status, "totalLength": "9", "completedLength": "4", "bittorrent": {}, "files": [{ "path": "/d/data/F/a.txt" }] });
        let s = read(&json!([real("active")]), &json!([meta]), data).unwrap().unwrap();
        assert_eq!(s, Status { gid: "2".into(), done: 4, total: Some(9), torrent: true, finished: None });
        assert_eq!(read(&json!([]), &json!([meta]), data).unwrap(), None, "took the description for the contents");
        assert_eq!(read(&json!([]), &json!([real("complete"), meta]), data).unwrap().unwrap().finished, Some(data.join("F")));
        assert!(read(&json!([]), &json!([{ "status": "error", "errorMessage": "gone" }]), data).unwrap_err().to_string().contains("gone"));
        for bad in ["/d/other", "/d/data", "/d/data/../x"] {
            assert!(top(Path::new(bad), data).is_err(), "{bad}");
        }
    }
}
