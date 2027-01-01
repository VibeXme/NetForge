//! Counts what each program sends and receives, from the events that Windows' own network monitor uses.
//! Runs only while somebody asks.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::ERROR_WMI_INSTANCE_NOT_FOUND;
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::core::GUID;
use windows_sys::w;

const PROVIDER: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
const IDLE: Duration = Duration::from_secs(10);

/// What a program has moved through one address of this PC since counting began.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    pub pid: u32,
    /// Unknown when it has ended already.
    pub path: Option<String>,
    pub local: IpAddr,
    pub rx: u64,
    pub tx: u64,
}

#[derive(Default)]
struct Counts {
    locals: Vec<IpAddr>,
    flows: HashMap<(u32, IpAddr), (u64, u64)>,
}

/// Process, bytes, both addresses, and whether they were sent.
fn read(id: u16, data: &[u8]) -> Option<(u32, u32, [IpAddr; 2], bool)> {
    let (v6, sent) = match id {
        10 | 42 => (false, true),
        11 | 43 => (false, false),
        26 | 58 => (true, true),
        27 | 59 => (true, false),
        _ => return None,
    };
    let number = |at: usize| Some(u32::from_ne_bytes(data.get(at..at + 4)?.try_into().unwrap()));
    let address = |n: usize| -> Option<IpAddr> {
        if v6 { Some(<[u8; 16]>::try_from(data.get(8 + n * 16..24 + n * 16)?).unwrap().into()) } else { Some(<[u8; 4]>::try_from(data.get(8 + n * 4..12 + n * 4)?).unwrap().into()) }
    };
    Some((number(0)?, number(4)?, [address(0)?, address(1)?], sent))
}

impl Counts {
    fn add(&mut self, (pid, size, ends, sent): (u32, u32, [IpAddr; 2], bool)) {
        // TCP and UDP name the two ends in different order, so this PC's own address decides.
        let Some(local) = ends.into_iter().find(|a| self.locals.contains(a)) else { return };
        let flow = self.flows.entry((pid, local)).or_default();
        *(if sent { &mut flow.1 } else { &mut flow.0 }) += size as u64;
    }
}

unsafe extern "system" fn note(event: *mut EVENT_RECORD) {
    unsafe {
        let e = &*event;
        let data = if e.UserData.is_null() { &[] } else { std::slice::from_raw_parts(e.UserData as *const u8, e.UserDataLength as usize) };
        if let Some(moved) = read(e.EventHeader.EventDescriptor.Id, data) {
            (*(e.UserContext as *const Mutex<Counts>)).lock().unwrap().add(moved);
        }
    }
}

#[repr(C)]
struct Properties {
    main: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

fn properties() -> Properties {
    let mut p: Properties = unsafe { std::mem::zeroed() };
    p.main.Wnode.BufferSize = size_of::<Properties>() as u32;
    p.main.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    p.main.Wnode.ClientContext = 1;
    p.main.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    p.main.BufferSize = 64;
    p.main.MaximumBuffers = 64;
    p.main.FlushTimer = 1;
    p.main.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    p
}

const NAME: *const u16 = w!("NetForge traffic");

/// Also ends one that a crash left behind.
pub fn end() -> io::Result<()> {
    match unsafe { ControlTraceW(CONTROLTRACE_HANDLE { Value: 0 }, NAME, &mut properties().main, EVENT_TRACE_CONTROL_STOP) } {
        0 | ERROR_WMI_INSTANCE_NOT_FOUND => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

struct Session {
    counts: Arc<Mutex<Counts>>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    fn start() -> io::Result<Self> {
        let ok = |code: u32| if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) };
        end()?;
        let counts = Arc::new(Mutex::new(Counts::default()));
        let mut session = Session { counts: counts.clone(), thread: None };
        unsafe {
            let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
            ok(StartTraceW(&mut handle, NAME, &mut properties().main))?;
            // 0x30: both kinds of addresses.
            ok(EnableTraceEx2(handle, &PROVIDER, EVENT_CONTROL_CODE_ENABLE_PROVIDER, 5, 0x30, 0, 0, std::ptr::null()))?;
            let mut file: EVENT_TRACE_LOGFILEW = std::mem::zeroed();
            file.LoggerName = NAME as _;
            file.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
            file.Anonymous2.EventRecordCallback = Some(note);
            file.Context = Arc::as_ptr(&counts) as *mut c_void;
            let trace = OpenTraceW(&mut file);
            if trace.Value == u64::MAX {
                return Err(io::Error::last_os_error());
            }
            session.thread = Some(std::thread::spawn(move || {
                // Until the session ends. `counts` has to live as long.
                ProcessTrace(&trace, 1, std::ptr::null(), std::ptr::null());
                CloseTrace(trace);
                drop(counts);
            }));
        }
        Ok(session)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let ended = end().is_ok();
        if let Some(t) = self.thread.take().filter(|_| ended) {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
pub struct Traffic {
    session: Option<(Session, Instant)>,
}

impl Traffic {
    /// All totals so far. The first call only starts the counting.
    pub fn read(&mut self, locals: Vec<IpAddr>, path: impl Fn(u32) -> Option<String>) -> io::Result<Vec<Flow>> {
        if self.session.is_none() {
            self.session = Some((Session::start()?, Instant::now()));
        }
        let (session, asked) = self.session.as_mut().unwrap();
        *asked = Instant::now();
        let mut counts = session.counts.lock().unwrap();
        counts.locals = locals;
        Ok(counts.flows.iter().map(|(&(pid, local), &(rx, tx))| Flow { pid, path: path(pid), local, rx, tx }).collect())
    }

    pub fn rest(&mut self) {
        self.session.take_if(|s| s.1.elapsed() > IDLE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_each_way() {
        let event = |ends: [[u8; 4]; 2], size: u32| [&7u32.to_ne_bytes()[..], &size.to_ne_bytes(), &ends[0], &ends[1], &[0; 12]].concat();
        let (here, there) = ([10, 0, 0, 2], [1, 1, 1, 1]);
        let mut c = Counts { locals: vec![here.into()], ..Default::default() };
        for (id, ends, size) in [(10, [there, here], 100), (11, [there, here], 1000), (43, [here, there], 10), (42, [there, here], 5), (10, [[127, 0, 0, 1]; 2], 9)] {
            c.add(read(id, &event(ends, size)).unwrap());
        }
        assert_eq!(c.flows, HashMap::from([((7, here.into()), (1010, 105))]));
        assert!(read(12, &[0; 50]).is_none() && read(10, &[0; 15]).is_none() && read(26, &[0; 39]).is_none() && read(26, &[0; 40]).is_some());
    }
}
