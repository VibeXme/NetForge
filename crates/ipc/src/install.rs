//! Tells the browsers of this Windows user about the native host.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::json;
use windows_registry::CURRENT_USER;

use crate::{CHROMIUM_ID, FIREFOX_ID, HOST_NAME};

/// Name, and where it looks for native hosts below `Software`.
const BROWSERS: [(&str, &str); 5] = [
    ("Chrome", r"Google\Chrome"),
    ("Edge", r"Microsoft\Edge"),
    ("Brave", r"BraveSoftware\Brave-Browser"),
    ("Chromium", "Chromium"),
    ("Firefox", "Mozilla"),
];

pub struct Installer {
    /// `Software`, except in tests.
    pub root: String,
    /// The app's folder, which gets the two manifests.
    pub dir: PathBuf,
}

impl Installer {
    pub fn new(dir: &Path) -> Self {
        Installer { root: "Software".into(), dir: dir.into() }
    }

    fn manifest(&self, browser: &str) -> PathBuf {
        self.dir.join(if browser == "Firefox" { "host-firefox.json" } else { "host-chromium.json" })
    }

    fn key(&self, place: &str) -> String {
        format!(r"{}\{place}\NativeMessagingHosts\{HOST_NAME}", self.root)
    }

    /// Doing it again is harmless, and corrects the path after the app has moved.
    pub fn install(&self, host: &Path) -> io::Result<()> {
        if !host.is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is missing", host.display())));
        }
        std::fs::create_dir_all(&self.dir)?;
        for browser in ["Chrome", "Firefox"] {
            let mut m = json!({ "name": HOST_NAME, "description": "Hands downloads to NetForge", "path": host, "type": "stdio" });
            if browser == "Firefox" {
                m["allowed_extensions"] = json!([FIREFOX_ID]);
            } else {
                m["allowed_origins"] = json!([format!("chrome-extension://{CHROMIUM_ID}/")]);
            }
            std::fs::write(self.manifest(browser), serde_json::to_vec_pretty(&m)?)?;
        }
        for (name, place) in BROWSERS {
            CURRENT_USER.create(self.key(place))?.set_string("", self.manifest(name).to_string_lossy())?;
        }
        Ok(())
    }

    /// The browsers that know the host.
    pub fn installed(&self) -> Vec<&'static str> {
        let knows = |(name, place): &(&str, &str)| {
            let path = CURRENT_USER.open(self.key(place)).and_then(|k| k.get_string(""));
            path.is_ok_and(|p| Path::new(&p) == self.manifest(name)) && self.manifest(name).is_file()
        };
        BROWSERS.iter().filter(|b| knows(b)).map(|b| b.0).collect()
    }

    pub fn uninstall(&self) -> io::Result<()> {
        for (name, place) in BROWSERS {
            if CURRENT_USER.open(self.key(place)).is_ok() {
                CURRENT_USER.remove_tree(self.key(place))?;
            }
            match std::fs::remove_file(self.manifest(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let root = format!(r"Software\NetForgeTest{}", std::process::id());
        let i = Installer { root: root.clone(), dir: dir.path().join("new") };
        assert!(i.install(&dir.path().join("none.exe")).is_err());
        let host = dir.path().join("host.exe");
        std::fs::write(&host, "").unwrap();
        i.install(&host).unwrap();
        i.install(&host).unwrap();
        assert_eq!(i.installed().len(), BROWSERS.len());
        let m: serde_json::Value = serde_json::from_slice(&std::fs::read(i.manifest("Edge")).unwrap()).unwrap();
        assert!(m["path"] == json!(host) && m["allowed_origins"][0] == format!("chrome-extension://{CHROMIUM_ID}/"));
        i.uninstall().unwrap();
        i.uninstall().unwrap();
        assert!(i.installed().is_empty() && !i.manifest("Firefox").exists());
        CURRENT_USER.remove_tree(root).unwrap();
    }
}
