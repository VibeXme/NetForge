//! Runs 7-Zip: progress, passwords and its complaints.

use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

use crate::{Error, Result, name, other};

/// Shared with whoever watches the work, and can end it.
#[derive(Debug, Default)]
pub struct Progress {
    percent: AtomicU8,
    cancel: AtomicBool,
    /// What came before this run of 7-Zip and its own part, in percent. No part means all of it.
    past: AtomicU8,
    part: AtomicU8,
}

impl Progress {
    pub fn percent(&self) -> u8 {
        self.percent.load(Relaxed)
    }

    pub(crate) fn share(&self, past: u64, part: u64, total: u64) {
        let percent = |n: u64| (u128::from(n) * 100 / u128::from(total.max(1))) as u8;
        self.past.store(percent(past), Relaxed);
        self.part.store(percent(part).max(1), Relaxed);
    }

    fn set(&self, percent: u8) {
        let part = match self.part.load(Relaxed) { 0 => 100, p => u32::from(p) };
        self.percent.store((u32::from(self.past.load(Relaxed)) + u32::from(percent) * part / 100).min(100) as u8, Relaxed);
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
}

pub struct Seven(pub PathBuf);

impl Seven {
    fn command(&self, arguments: &[impl AsRef<str>]) -> Command {
        const NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new(&self.0);
        // Names mean themselves, without wildcards. Progress and complaints come apart from the data.
        c.args(["-sccUTF-8", "-scsUTF-8", "-spd", "-bsp2", "-bse2"]);
        c.args(arguments.iter().map(AsRef::as_ref));
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(NO_WINDOW);
        c
    }

    /// Does something with an archive that exists. Returns the output too when it fails.
    pub fn read(&self, archive: &Path, arguments: &[&str], password: Option<&str>, progress: &Progress) -> (Vec<u8>, Result<bool>) {
        let path = archive.display().to_string();
        let mut out = vec![];
        // A test of the outer layer covers the tar in it, which has no checksums of its own.
        let result = if name::holds_tar(archive) && arguments[0] != "t" {
            let outer = self.command(&["x", "-so", "--", &path]);
            let inner = self.command(&[arguments, &["-si", "-ttar"]].concat());
            self.run(Some(outer), inner, None, &mut out, progress)
        } else {
            self.run(None, self.command(&[arguments, &["--", &path]].concat()), Some(password), &mut out, progress)
        };
        let split = name::volumes(archive).len() > 1 || path.ends_with(".001") || path.to_lowercase().contains(".part");
        (out, result.map_err(|e| if matches!(&e, Error::Other(t) if split && t.contains("Unexpected end of")) { Error::Missing } else { e }))
    }

    pub fn write(&self, arguments: &[String], password: Option<&str>, progress: &Progress) -> Result<()> {
        let mut c = self.command(arguments);
        if password.is_some() {
            // Asks for it, instead of taking it from here, where other programs could see it.
            c = self.command(&[&["-p".to_owned()], arguments].concat());
        }
        complete(self.run(None, c, Some(password), &mut vec![], progress)?)
    }

    pub fn pour(&self, arguments: &[String], out: &mut (dyn Write + Send), progress: &Progress) -> Result<()> {
        complete(self.run(None, self.command(arguments), None, out, progress)?)
    }

    fn run(&self, first: Option<Command>, mut last: Command, password: Option<Option<&str>>, out: &mut (dyn Write + Send), progress: &Progress) -> Result<bool> {
        let gone = |e: io::Error| if e.kind() == io::ErrorKind::NotFound { Error::Other("7-Zip is missing. Run scripts\\fetch-tools.ps1".into()) } else { e.into() };
        let mut children: Vec<Child> = vec![];
        if let Some(mut c) = first {
            let mut child = c.spawn().map_err(gone)?;
            last.stdin(child.stdout.take().unwrap());
            children.push(child);
        }
        let password = password.flatten();
        if password.is_some() {
            last.stdin(Stdio::piped());
        }
        match last.spawn() {
            Ok(c) => children.push(c),
            Err(e) => {
                stop(&mut children);
                return Err(gone(e));
            }
        }
        // The command still holds its end of the pipe, which would keep the first program waiting for ever.
        drop(last);
        let child = children.last_mut().unwrap();
        if let Some(p) = password {
            // Once to enter it and once to repeat it. 7-Zip may end without reading it.
            let _ = child.stdin.take().unwrap().write_all(format!("{p}\n{p}\n").as_bytes());
        }
        let mut stdout = child.stdout.take().unwrap();
        let errors: Vec<_> = children.iter_mut().map(|c| c.stderr.take().unwrap()).collect();

        let (codes, copied, said) = thread::scope(|s| {
            let copy = s.spawn(move || io::copy(&mut stdout, out));
            let listen: Vec<_> = errors.into_iter().enumerate().map(|(i, e)| s.spawn(move || watch(e, (i == 0).then_some(progress)))).collect();
            let mut codes = vec![None; children.len()];
            while codes.iter().any(Option::is_none) {
                // A full disk ends the copy while 7-Zip still wants to write.
                if progress.cancelled() || copy.is_finished() && codes.iter().all(Option::is_none) && children.len() == 1 && !wait_a_little(&mut children[0]) {
                    stop(&mut children);
                }
                for (code, c) in codes.iter_mut().zip(&mut children) {
                    if code.is_none() {
                        *code = c.try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1));
                    }
                }
                thread::sleep(Duration::from_millis(15));
            }
            let said: Vec<String> = listen.into_iter().map(|l| l.join().unwrap_or_default()).collect();
            (codes, copy.join().unwrap(), said)
        });
        if progress.cancelled() {
            return Err(Error::Cancelled);
        }
        copied?;
        let worst = codes.into_iter().flatten().map(|c| if c < 0 { 255 } else { c }).max().unwrap_or(255);
        // The first program only complains about the pipe when the second has stopped.
        let said = said.into_iter().rev().find(|t| !t.is_empty()).unwrap_or_default();
        match worst {
            0 => Ok(true),
            1 => Ok(false),
            _ if said.contains("Wrong password") || password.is_none() && said.contains("Break signaled") => Err(Error::Locked { wrong: password.is_some() }),
            _ if said.contains("Missing volume") => Err(Error::Missing),
            _ => other(complaint(&said)),
        }
    }
}

/// Anything that was left out makes a new archive useless as a copy.
fn complete(clean: bool) -> Result<()> {
    if clean { Ok(()) } else { other("Some files couldn't be read, so no archive was made. Close the programs that use them.") }
}

/// Whether it ended by itself.
fn wait_a_little(child: &mut Child) -> bool {
    (0..100).any(|_| {
        let done = child.try_wait().is_ok_and(|s| s.is_some());
        if !done { thread::sleep(Duration::from_millis(20)) }
        done
    })
}

fn stop(children: &mut [Child]) {
    for c in children {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Keeps the complaints, and turns "  5% 12 - name" into progress.
fn watch(mut from: impl Read, progress: Option<&Progress>) -> String {
    let (mut buffer, mut line, mut kept) = ([0; 4096], vec![], String::new());
    while let Ok(n) = from.read(&mut buffer) {
        if n == 0 {
            break;
        }
        for &b in &buffer[..n] {
            if !matches!(b, b'\r' | b'\n' | 8) {
                line.push(b);
                continue;
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            let percent = text.split_once('%').and_then(|(n, _)| n.parse::<u8>().ok());
            if let Some(p) = percent {
                if let Some(to) = progress {
                    to.set(p.min(100));
                }
            } else if !text.is_empty() && !text.contains("M Scan") && kept.len() < 20_000 {
                kept += text;
                kept.push('\n');
            }
            line.clear();
        }
    }
    kept
}

fn complaint(said: &str) -> String {
    if said.contains("Is not archive") || said.contains("Cannot open the file as") && !said.contains("Unexpected end") {
        return "This isn't an archive that NetForge can open, or it is damaged.".into();
    }
    let known = [("not enough space", "The disk is full."), ("CRC Failed", "The archive is damaged: a checksum doesn't match."), ("Data Error", "The archive is damaged."), ("Headers Error", "The archive is damaged.")];
    if let Some((_, text)) = known.iter().find(|(mark, _)| said.contains(mark)) {
        return text.to_string();
    }
    let lines: Vec<&str> = said.lines().filter(|l| !["ERRORS:", "ERROR:"].contains(l)).take(3).collect();
    if lines.is_empty() { "7-Zip stopped without saying why.".into() } else { format!("7-Zip: {}", lines.join(" ")) }
}
