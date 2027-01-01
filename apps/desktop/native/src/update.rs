//! Loads newer releases by itself. Their setup runs once NetForge has closed.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{Answer, App, text};

const PAGE: &str = env!("CARGO_PKG_REPOSITORY");
const EVERY: Duration = Duration::from_secs(6 * 3600);

/// A checked setup that waits for NetForge to close.
#[derive(Clone, Debug, PartialEq)]
pub struct Ready {
    pub version: String,
    pub setup: PathBuf,
}

impl Ready {
    /// The setup waits until this program has ended.
    pub fn install(&self, reopen: bool) {
        let mut setup = Command::new(&self.setup);
        setup.arg("/S");
        if reopen {
            setup.arg("/REOPEN");
        }
        if let Err(e) = setup.spawn() {
            eprintln!("The update couldn't start: {e}");
        }
    }
}

#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    url: String,
    sum: String,
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let all: Vec<u32> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    all.try_into().ok()
}

/// The release in GitHub's answer, if it is newer than `now` and has a setup with a checksum.
fn newer(answer: &Value, now: &str) -> Option<Release> {
    let [a, b, c] = parts(answer["tag_name"].as_str()?.strip_prefix('v')?)?;
    if [a, b, c] <= parts(now)? {
        return None;
    }
    let version = format!("{a}.{b}.{c}");
    let url = format!("{PAGE}/releases/download/v{version}/NetForge_{version}_x64-setup.exe");
    let asset = answer["assets"].as_array()?.iter().find(|f| f["browser_download_url"] == url.as_str())?;
    let sum = asset["digest"].as_str()?.strip_prefix("sha256:").filter(|s| s.len() == 64)?.to_lowercase();
    Some(Release { version, url, sum })
}

/// Windows 11 has curl, which follows the system's own route and certificates.
fn curl(args: &[&str]) -> Answer<Vec<u8>> {
    let exe = Path::new(&std::env::var_os("SystemRoot").ok_or("Windows has no folder")?).join(r"System32\curl.exe");
    let agent = concat!("NetForge/", env!("CARGO_PKG_VERSION"));
    let done = Command::new(exe).args(["-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "30", "-A", agent]).args(args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output().map_err(text)?;
    if done.status.success() { Ok(done.stdout) } else { Err(String::from_utf8_lossy(&done.stderr).trim().into()) }
}

fn look(dir: &Path) -> Answer<Option<Ready>> {
    let api = PAGE.replace("https://github.com/", "https://api.github.com/repos/") + "/releases/latest";
    let answer = serde_json::from_slice(&curl(&["--max-time", "60", &api])?).map_err(text)?;
    let Some(new) = newer(&answer, env!("CARGO_PKG_VERSION")) else {
        // The setup of this version may be in there.
        let _ = std::fs::remove_dir_all(dir);
        return Ok(None);
    };
    let setup = dir.join(format!("NetForge_{}.exe", new.version));
    let good = |p: &Path| dl_engine::sha256(p).is_ok_and(|s| s == new.sum);
    if !good(&setup) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(text)?;
        let part = setup.with_extension("part");
        // Slow enough to leave room for games and calls.
        curl(&["--limit-rate", "5M", "--speed-limit", "1000", "--speed-time", "60", "-o", &part.to_string_lossy(), &new.url])?;
        if !good(&part) {
            return Err("the update didn't match its checksum".into());
        }
        std::fs::rename(&part, &setup).map_err(text)?;
    }
    Ok(Some(Ready { version: new.version, setup }))
}

/// Only an installed NetForge updates itself.
pub fn start(app: Arc<App>, data: &Path) {
    let dir = data.join("update");
    if !std::env::current_exe().is_ok_and(|e| e.with_file_name("uninstall.exe").is_file()) {
        return;
    }
    std::thread::spawn(move || {
        let mut last: Option<Instant> = None;
        loop {
            if app.engine.app_prefs().auto_update && last.is_none_or(|t| t.elapsed() >= EVERY) {
                last = Some(Instant::now());
                match look(&dir) {
                    Ok(Some(ready)) => app.post.tell(move |g| g.update = Some(ready)),
                    Ok(None) => {}
                    Err(e) => eprintln!("Looking for an update: {e}"),
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn takes_only_newer_releases_of_its_own() {
        let answer = |tag: &str, url: &str, sum: &str| json!({ "tag_name": tag, "assets": [{ "browser_download_url": url, "digest": sum }] });
        let own = |v: &str| format!("{PAGE}/releases/download/v{v}/NetForge_{v}_x64-setup.exe");
        let sum = format!("sha256:{}", "AB".repeat(32));
        let new = newer(&answer("v0.10.0", &own("0.10.0"), &sum), "0.9.3").unwrap();
        assert_eq!((new.version.as_str(), new.sum), ("0.10.0", "ab".repeat(32)));
        assert_eq!(newer(&answer("v0.9.3", &own("0.9.3"), &sum), "0.9.3"), None);
        assert_eq!(newer(&answer("v0.9.2", &own("0.9.2"), &sum), "0.9.3"), None);
        assert_eq!(newer(&answer("v1.0.0", "https://example.com/NetForge_1.0.0_x64-setup.exe", &sum), "0.9.3"), None);
        assert_eq!(newer(&answer("v1.0.0", &own("1.0.0"), ""), "0.9.3"), None);
        assert_eq!(newer(&answer(r"v1.0.0\..", &own("1.0.0"), &sum), "0.9.3"), None);
        assert_eq!(newer(&json!({ "message": "rate limit" }), "0.9.3"), None);
    }
}
