//! The private line between the app and the service: one line of JSON each way over a named pipe.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::net::IpAddr;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use multi_nic::{Adapter, AdapterSource, System};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use crate::core::{Core, Enforcer, Status};
use crate::probe::{Probe, probe};
use crate::programs::Watch;
use crate::rules::Config;
use crate::traffic::{Flow, Traffic};
use crate::wide;

pub const PIPE: &str = r"\\.\pipe\netforge-router";
/// Reading, writing, waiting, and the attributes that Windows always asks for.
/// Without the right to open the service's end of the pipe.
const ACCESS: u32 = 0x0010_0083;
/// In the tests the service runs as the user, who then needs every right.
const TO_USER: u32 = if cfg!(test) { 0x001f_01ff } else { ACCESS };
const LONGEST: u64 = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Ask {
    Status,
    Set { config: Config },
    Traffic,
    /// NetForge closes.
    Bye,
    /// Sends marked packets through this adapter, and sees what becomes of them.
    Probe { adapter: String },
}

/// The service's own version. Raise it when the service changes, so that the app offers to update it, which needs administrator rights.
pub const VERSION: &str = "0.3.0";
/// Whether a service with this version is the same as this one.
pub fn is_current(version: &str) -> bool {
    [VERSION, "0.2.0"].contains(&version)
}

/// Older services leave out what they don't know.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    pub version: String,
    pub config: Config,
    /// Routing is on, and not waiting for NetForge.
    pub active: bool,
    pub rules: Vec<Status>,
    pub problems: Vec<String>,
    /// Why the change was refused. The old rules stay.
    pub error: Option<String>,
    pub traffic: Vec<Flow>,
    pub probe: Option<Probe>,
}

/// All that the service works with.
pub struct Hub<E> {
    pub core: Core<E>,
    watch: Watch,
    adapters: Vec<Adapter>,
    traffic: Traffic,
}

impl<E: Enforcer> Hub<E> {
    pub fn new(core: Core<E>) -> Self {
        Hub { core, watch: Watch::default(), adapters: vec![], traffic: Traffic::default() }
    }

    fn refresh(&mut self) {
        let running = if self.core.watches() { self.watch.update() } else { vec![] };
        self.core.refresh(&self.adapters, &running);
    }

    fn answer(&mut self, line: &str) -> Answer {
        self.core.hello();
        let mut answer = Answer::default();
        let error = match serde_json::from_str(line) {
            Ok(Ask::Status | Ask::Probe { .. }) => None,
            Ok(Ask::Set { config }) => self.core.set(config).err(),
            Ok(Ask::Bye) => {
                self.core.bye();
                None
            }
            Ok(Ask::Traffic) => {
                let paths: HashMap<u32, String> = self.watch.update().into_iter().map(|p| (p.id, p.path)).collect();
                let locals = self.adapters.iter().flat_map(|a| a.ipv4.iter().copied().map(IpAddr::V4).chain(a.ipv6.iter().copied().map(IpAddr::V6))).collect();
                match self.traffic.read(locals, |pid| paths.get(&pid).cloned()) {
                    Ok(t) => {
                        answer.traffic = t;
                        None
                    }
                    Err(e) => Some(format!("the traffic couldn't be counted: {e}")),
                }
            }
            Err(e) => Some(e.to_string()),
        };
        self.refresh();
        let core = &self.core;
        Answer { version: VERSION.into(), config: core.config().clone(), active: core.active(), rules: core.status().to_vec(), problems: core.problems(), error, ..answer }
    }
}

/// Blocks for a moment. `NotFound` means that the service isn't running.
pub fn ask(pipe: &str, what: &Ask) -> io::Result<Answer> {
    let mut tries = 0;
    let file = loop {
        match OpenOptions::new().access_mode(ACCESS).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 40 => std::thread::sleep(Duration::from_millis(50)),
            other => break other?,
        }
        tries += 1;
    };
    let mut line = serde_json::to_vec(what)?;
    line.push(b'\n');
    (&file).write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(file).read_line(&mut answer)?;
    Ok(serde_json::from_str(&answer)?)
}

/// Lets in Windows itself, administrators and `user`, and nobody from the network.
fn open(pipe: &str, user: &str, first: bool) -> io::Result<NamedPipeServer> {
    let text = wide(format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x{TO_USER:x};;;{user})"));
    let mut descriptor = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut security = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
    let mut options = ServerOptions::new();
    options.first_pipe_instance(first).reject_remote_clients(true);
    // SAFETY: the descriptor lives until after the call.
    let server = unsafe { options.create_with_security_attributes_raw(pipe, &mut security as *mut _ as _) };
    unsafe { LocalFree(descriptor as _) };
    server
}

/// Serves until dropped, and keeps an eye on the adapters.
pub async fn serve<E: Enforcer + 'static>(pipe: &str, user: &str, hub: Arc<Mutex<Hub<E>>>) -> io::Result<()> {
    let mut next = open(pipe, user, true)?;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut round = 0u64;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                round += 1;
                let mut hub = hub.lock().unwrap();
                if round % 4 == 1 && let Ok(list) = System.list() {
                    hub.adapters = list;
                    hub.traffic.rest();
                } else if !hub.core.watches() {
                    continue;
                }
                hub.refresh();
            }
            joined = next.connect() => {
                let server = std::mem::replace(&mut next, open(pipe, user, false)?);
                if joined.is_ok() {
                    let hub = hub.clone();
                    tokio::spawn(async move { tokio::time::timeout(Duration::from_secs(15), talk(server, hub)).await });
                }
            }
        }
    }
}

async fn talk<E: Enforcer>(server: NamedPipeServer, hub: Arc<Mutex<Hub<E>>>) -> io::Result<()> {
    let (read, mut write) = tokio::io::split(server);
    let mut lines = tokio::io::BufReader::new(read.take(LONGEST)).lines();
    while let Some(line) = lines.next_line().await? {
        let mut answer = hub.lock().unwrap().answer(&line);
        if let Ok(Ask::Probe { adapter }) = serde_json::from_str(&line) {
            let found = hub.lock().unwrap().adapters.iter().find(|a| a.id == adapter).cloned();
            let result = tokio::task::spawn_blocking(move || probe(&found.ok_or_else(|| io::Error::other("this connection is offline"))?)).await?;
            (answer.probe, answer.error) = result.map_or_else(|e| (None, Some(e.to_string())), |p| (Some(p), None));
        }
        let mut text = serde_json::to_vec(&answer)?;
        text.push(b'\n');
        write.write_all(&text).await?;
        write.flush().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::Fake;
    use crate::rules::{Rule, Setup};
    use crate::setup::user;

    #[tokio::test(flavor = "multi_thread")]
    async fn talks_to_its_user_only() {
        let dir = tempfile::tempdir().unwrap();
        let core = || Arc::new(Mutex::new(Hub::new(Core::open(Fake::default(), dir.path().join("rules.json"), r"C:\Windows".into()).unwrap())));
        let pipe = |n: &str| format!("{PIPE}-test-{n}-{}", std::process::id());
        let (ours, theirs) = (pipe("ours"), pipe("theirs"));
        let blocking = |p: String, a: Ask| tokio::task::spawn_blocking(move || ask(&p, &a));

        assert_eq!(blocking(ours.clone(), Ask::Status).await.unwrap().unwrap_err().kind(), io::ErrorKind::NotFound);
        let (p, c) = (ours.clone(), core());
        tokio::spawn(async move { serve(&p, &user().unwrap(), c).await });
        // The "local service" account, which isn't this one.
        let (p, c) = (theirs.clone(), core());
        tokio::spawn(async move { serve(&p, "S-1-5-19", c).await });
        tokio::time::sleep(Duration::from_millis(300)).await;

        let set = |exe: &str| {
            let rules = vec![Rule { exe: exe.into(), adapter: "gone".into(), strict: true, ..Default::default() }];
            Ask::Set { config: Config { setup: Setup { rules, ..Default::default() }, ..Default::default() } }
        };
        let a = blocking(ours.clone(), set(r"D:\a.exe")).await.unwrap().unwrap();
        assert!(a.error.is_none() && a.rules[0].state == crate::rules::State::Blocked);
        let a = blocking(ours.clone(), set(r"C:\Windows\explorer.exe")).await.unwrap().unwrap();
        assert!(a.error.is_some() && a.rules[0].rule.exe == r"D:\a.exe");
        let many: Vec<_> = (0..20).map(|_| blocking(ours.clone(), Ask::Status)).collect();
        for m in many {
            assert_eq!(m.await.unwrap().unwrap().rules.len(), 1);
        }
        assert!(open(&ours, &user().unwrap(), true).is_err(), "somebody else could pose as the service");
        assert_eq!(blocking(theirs, Ask::Status).await.unwrap().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
