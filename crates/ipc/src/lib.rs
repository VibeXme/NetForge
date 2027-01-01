//! How the browser extension reaches the app: a native host hands over the port and the token,
//! and everything after that is authenticated HTTP on 127.0.0.1.

pub mod install;
pub mod server;

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HOST_NAME: &str = "app.netforge.host";
/// Follows from "key" in extension/manifest.json.
pub const CHROMIUM_ID: &str = "ehhfckhakmnkfdemoeiflhlcpdiihdgk";
pub const FIREFOX_ID: &str = "bridge@netforge.app";

/// The app's own folder. Windows lets only this user, administrators and the system read it.
pub fn data_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("app.netforge.desktop"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn random() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("Windows has no random numbers");
    hex(&bytes)
}

/// Shows that the other side knows the token, without sending it.
pub fn proof(token: &str, nonce: &str) -> String {
    hex(&Sha256::digest(format!("netforge-hello:{nonce}:{token}")))
}

/// Where the app listens, kept in a file for the native host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bridge {
    pub port: u16,
    pub token: String,
}

impl Bridge {
    pub fn read(dir: &Path) -> Option<Bridge> {
        let b: Bridge = serde_json::from_slice(&std::fs::read(dir.join("bridge.json")).ok()?).ok()?;
        (b.token.len() == 64 && b.token.bytes().all(|c| c.is_ascii_hexdigit())).then_some(b)
    }

    /// Keeps the token of this installation, and makes one the first time.
    pub fn open(dir: &Path, port: u16) -> io::Result<Bridge> {
        let token = Bridge::read(dir).map_or_else(random, |b| b.token);
        let b = Bridge { port, token };
        let new = dir.join("bridge.json.new");
        std::fs::write(&new, serde_json::to_vec(&b)?)?;
        std::fs::rename(new, dir.join("bridge.json"))?;
        Ok(b)
    }

    /// Whether NetForge itself answers there. After a crash, another program may have got the port.
    pub fn is_alive(&self) -> bool {
        self.hello().unwrap_or(false)
    }

    fn hello(&self) -> io::Result<bool> {
        let nonce = random();
        let mut s = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_millis(300))?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        write!(s, "GET /v1/hello?{nonce} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", self.port)?;
        let mut answer = String::new();
        s.take(4096).read_to_string(&mut answer)?;
        Ok(answer.ends_with(&proof(&self.token, &nonce)))
    }
}
