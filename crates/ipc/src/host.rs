//! `netforge-host`: browsers start it to learn where the app listens.
//! `netforge-host install` and `uninstall` do the same as the buttons in the app.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ipc::install::Installer;
use ipc::{Bridge, data_dir};
use serde_json::{Value, json};

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        Some("install") => install(),
        Some("uninstall") => folder().and_then(|d| Installer::new(&d).uninstall()).map(|()| println!("Removed.")),
        // Browsers pass the extension's name, or the manifest.
        _ => talk(),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn folder() -> io::Result<PathBuf> {
    data_dir().ok_or_else(|| io::Error::other("Windows didn't say where app data goes"))
}

fn install() -> io::Result<()> {
    let installer = Installer::new(&folder()?);
    installer.install(&std::env::current_exe()?)?;
    println!("Ready for {}.", installer.installed().join(", "));
    Ok(())
}

fn talk() -> io::Result<()> {
    let message = read(&mut io::stdin().lock())?;
    let answer = match connect(&folder()?, message["start"] == true) {
        Ok(b) => json!({ "port": b.port, "token": b.token }),
        Err(why) => json!({ "error": why }),
    };
    let text = answer.to_string();
    let mut out = io::stdout().lock();
    out.write_all(&(text.len() as u32).to_le_bytes())?;
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn read(from: &mut impl Read) -> io::Result<Value> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > 64 * 1024 {
        return Err(io::Error::other("the message is too long"));
    }
    let mut text = vec![0; len as usize];
    from.read_exact(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}

fn connect(dir: &Path, start: bool) -> Result<Bridge, String> {
    let alive = || Bridge::read(dir).filter(Bridge::is_alive);
    if let Some(b) = alive() {
        return Ok(b);
    }
    if !start {
        return Err("closed".into());
    }
    let app = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("netforge-desktop.exe");
    launch(&app).map_err(|e| format!("NetForge couldn't start: {e}"))?;
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(b) = alive() {
            return Ok(b);
        }
    }
    Err("NetForge didn't answer".into())
}

fn launch(app: &Path) -> io::Result<()> {
    let mut command = Command::new(app);
    // The app must not keep the browser's pipes open.
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Firefox ends everything in the host's job when the host is done. Some jobs forbid leaving.
        const BREAKAWAY: u32 = 0x0100_0000;
        if command.creation_flags(BREAKAWAY).spawn().is_ok() {
            return Ok(());
        }
        command.creation_flags(0);
    }
    command.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_browser_messages() {
        let mut ok = 14u32.to_le_bytes().to_vec();
        ok.extend(br#"{"start":true}"#);
        assert_eq!(read(&mut &ok[..]).unwrap()["start"], true);
        assert!(read(&mut &u32::MAX.to_le_bytes()[..]).is_err());
        assert!(read(&mut &ok[..9]).is_err());
    }
}
