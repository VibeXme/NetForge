//! Windows' own "policy-based QoS", which also exists on Home: it marks a program's packets on their way out.
//! Only temporary policies, which a restart removes by itself. They work on any network, without a registry change.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde::Serialize;

use crate::metric::remove;

/// Names come as data and never become part of the script.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$job = [Console]::In.ReadToEnd() | ConvertFrom-Json
$old = @(Get-NetQosPolicy -PolicyStore ActiveStore | Where-Object { $_.Name -like 'NetForge-*' })
if (-not $job.all) { $old = @($old | Where-Object { $job.remove -contains $_.Name }) }
$old | ForEach-Object { Remove-NetQosPolicy -Name $_.Name -PolicyStore ActiveStore -Confirm:$false }
foreach ($m in $job.add) {
    New-NetQosPolicy -Name $m.name -AppPathNameMatchCondition $m.path -DSCPAction $m.dscp -NetworkProfile All -PolicyStore ActiveStore | Out-Null
}
"#;

#[derive(Serialize)]
struct Mark<'a> {
    name: String,
    path: &'a str,
    dscp: u8,
}

#[derive(Serialize)]
struct Job<'a> {
    /// Everything of ours, also from before a crash.
    all: bool,
    remove: Vec<String>,
    add: Vec<Mark<'a>>,
}

fn run(job: &Job) -> io::Result<()> {
    const NO_WINDOW: u32 = 0x0800_0000;
    let shell = crate::setup::windows().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(shell).args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
        .creation_flags(NO_WINDOW).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    child.stdin.take().unwrap().write_all(&serde_json::to_vec(job)?)?;
    let out = child.wait_with_output()?;
    let why = String::from_utf8_lossy(&out.stderr);
    if out.status.success() { Ok(()) } else { Err(io::Error::other(format!("packets couldn't be marked: {}", why.lines().next().unwrap_or_default()))) }
}

/// Removes what a crash may have left.
pub fn clean(file: &Path) -> io::Result<()> {
    if file.exists() {
        run(&Job { all: true, remove: vec![], add: vec![] })?;
    }
    remove(file)
}

/// Works in the background, as PowerShell needs a second or two.
pub struct Marks {
    send: Option<Sender<Vec<(String, u8)>>>,
    thread: Option<JoinHandle<()>>,
    problem: Arc<Mutex<Option<String>>>,
}

impl Marks {
    /// The file only says that there may be policies of ours.
    pub fn open(file: PathBuf) -> Self {
        let (send, jobs) = channel::<Vec<(String, u8)>>();
        let problem = Arc::new(Mutex::new(None));
        let tell = problem.clone();
        let thread = std::thread::spawn(move || {
            let mut state = State { file, now: HashMap::new(), count: 0 };
            let report = |r: io::Result<()>| *tell.lock().unwrap() = r.err().map(|e| e.to_string());
            report(clean(&state.file));
            while let Ok(mut wanted) = jobs.recv() {
                // Only the latest counts.
                while let Ok(newer) = jobs.try_recv() {
                    wanted = newer;
                }
                report(state.change(wanted));
            }
            let _ = state.change(vec![]);
        });
        Marks { send: Some(send), thread: Some(thread), problem }
    }

    pub fn set(&self, wanted: Vec<(String, u8)>) {
        let _ = self.send.as_ref().unwrap().send(wanted);
    }

    pub fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap().clone()
    }
}

impl Drop for Marks {
    /// Waits until the last mark is gone.
    fn drop(&mut self) {
        self.send = None;
        let _ = self.thread.take().unwrap().join();
    }
}

struct State {
    file: PathBuf,
    now: HashMap<(String, u8), String>,
    count: u32,
}

impl State {
    fn change(&mut self, mut wanted: Vec<(String, u8)>) -> io::Result<()> {
        wanted.sort();
        wanted.dedup_by(|a, b| a.0 == b.0);
        let old: Vec<_> = self.now.keys().filter(|k| !wanted.contains(k)).cloned().collect();
        let new: Vec<_> = wanted.into_iter().filter(|w| !self.now.contains_key(w)).collect();
        if old.is_empty() && new.is_empty() {
            return Ok(());
        }
        std::fs::write(&self.file, "")?;
        let mut names = vec![];
        let add = new.iter().map(|(path, dscp)| {
            self.count += 1;
            names.push(format!("NetForge-{}", self.count));
            Mark { name: names.last().unwrap().clone(), path, dscp: *dscp }
        }).collect();
        let job = Job { all: false, remove: old.iter().map(|k| self.now[k].clone()).collect(), add };
        if let Err(e) = run(&job) {
            // Half of it may be done, so everything goes, and the next change starts afresh.
            self.now.clear();
            clean(&self.file)?;
            return Err(e);
        }
        self.now.retain(|k, _| !old.contains(k));
        self.now.extend(new.into_iter().zip(names));
        if self.now.is_empty() { remove(&self.file) } else { Ok(()) }
    }
}
