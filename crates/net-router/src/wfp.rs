//! The Windows Filtering Platform, which the Windows firewall uses too.

use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{FWP_E_ALREADY_EXISTS, FWP_E_CONDITION_NOT_FOUND, FWP_E_FILTER_NOT_FOUND, FWP_E_NOT_FOUND, FWP_E_PROVIDER_CONTEXT_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND, HANDLE, HMODULE};
use windows_sys::Win32::NetworkManagement::IpHelper::ConvertInterfaceIndexToLuid;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::core::GUID;
use windows_sys::{s, w};

use crate::rules::{Action, PROGRAMS};
use crate::wide;

/// Every object of ours has a known name, so leftovers of a crash can be found and removed.
const fn id(kind: u16, n: u16) -> GUID {
    GUID { data1: 0x6e66_7231, data2: kind, data3: n, data4: [0x9a, 0x51, 0x4e, 0x46, 0x2d, 0x52, 0x54, 0x52] }
}
const SUBLAYER: GUID = id(0, 0);
const ROUTE: u16 = 1;
const FILTER: u16 = 2;
/// A program has at most two families with three filters each.
const FILTERS: u16 = PROGRAMS as u16 * 6;
const ROUTES: u16 = PROGRAMS as u16 * 2;

type Add = unsafe extern "system" fn(HANDLE, *const FWPM_PROVIDER_CONTEXT3, FWP_IP_VERSION, u64, u32, *const FWPM_FILTER_CONDITION0, *const c_void) -> u32;
type Delete = unsafe extern "system" fn(HANDLE, *const GUID) -> u32;

pub struct Engine {
    handle: HANDLE,
    add: Add,
    delete: Delete,
    /// Filters and routes that may exist. All of them, until the leftovers of a crash are gone.
    used: (u16, u16),
}

// SAFETY: the handle may be used from any thread, and `&mut self` keeps calls apart.
unsafe impl Send for Engine {}

fn ok(what: &str, code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::other(format!("{what}: {} (0x{code:08x})", io::Error::from_raw_os_error(code as i32)))) }
}

/// Windows ignores every route of ours while its "route policies" are off, as they normally are.
/// On until dropped, and at most until Windows restarts.
pub struct Policies(Vec<&'static str>);

impl Policies {
    pub fn on() -> io::Result<Self> {
        let mut ours = Policies(vec![]);
        for family in ["ipv4", "ipv6"] {
            // The words depend on Windows' language, but a change shows in any of them.
            let show = || netsh(&[family, "show", "global", "store=active"]);
            let before = show()?;
            netsh(&[family, "set", "global", "routepolicies=enabled", "store=active"])?;
            if show()? != before {
                ours.0.push(family);
            }
        }
        Ok(ours)
    }
}

impl Drop for Policies {
    fn drop(&mut self) {
        for family in &self.0 {
            let _ = netsh(&[family, "set", "global", "routepolicies=disabled", "store=active"]);
        }
    }
}

fn netsh(arguments: &[&str]) -> io::Result<Vec<u8>> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(crate::setup::windows().join(r"System32\netsh.exe")).arg("interface").args(arguments).creation_flags(NO_WINDOW).output()?;
    if out.status.success() { Ok(out.stdout) } else { Err(io::Error::other(format!("Windows refused to turn on route policies: {}", String::from_utf8_lossy(&out.stdout).trim()))) }
}

/// The program's path as the filter engine wants it. It lives until dropped.
struct AppId(*mut FWP_BYTE_BLOB);

impl AppId {
    fn of(exe: &str) -> io::Result<Self> {
        let mut blob = null_mut();
        ok("finding the program", unsafe { FwpmGetAppIdFromFileName0(wide(exe).as_ptr(), &mut blob) })?;
        Ok(AppId(blob))
    }
}

impl Drop for AppId {
    fn drop(&mut self) {
        unsafe { FwpmFreeMemory0(&mut self.0 as *mut _ as *mut *mut c_void) }
    }
}

fn when(field: GUID, test: FWP_MATCH_TYPE, r#type: FWP_DATA_TYPE, value: FWP_CONDITION_VALUE0_0) -> FWPM_FILTER_CONDITION0 {
    FWPM_FILTER_CONDITION0 { fieldKey: field, matchType: test, conditionValue: FWP_CONDITION_VALUE0 { r#type, Anonymous: value } }
}

impl Engine {
    /// Needs administrator rights. With `dynamic`, Windows removes everything when this is dropped.
    pub fn open(dynamic: bool) -> io::Result<Self> {
        unsafe {
            let dll: HMODULE = LoadLibraryExW(w!("fwpuclnt.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            let too_old = || io::Error::new(io::ErrorKind::Unsupported, "this version of Windows can't route single programs; Windows 11 is needed");
            if dll.is_null() {
                return Err(io::Error::last_os_error());
            }
            let add = GetProcAddress(dll, s!("FwpmConnectionPolicyAdd0")).ok_or_else(too_old)?;
            let delete = GetProcAddress(dll, s!("FwpmConnectionPolicyDeleteByKey0")).ok_or_else(too_old)?;
            let session = FWPM_SESSION0 { flags: if dynamic { FWPM_SESSION_FLAG_DYNAMIC } else { 0 }, txnWaitTimeoutInMSec: 5000, ..Default::default() };
            let mut handle = null_mut();
            ok("opening the filter engine", FwpmEngineOpen0(null(), 10, null(), &session, &mut handle))?; // 10: RPC_C_AUTHN_WINNT
            // SAFETY: the signatures are those of fwpmu.h in SDK 26100.
            Ok(Engine { handle, add: std::mem::transmute::<unsafe extern "system" fn() -> isize, Add>(add), delete: std::mem::transmute::<unsafe extern "system" fn() -> isize, Delete>(delete), used: (FILTERS, ROUTES) })
        }
    }

    /// Replaces everything in one step, so there is never a moment without the kill-switch.
    /// Says for each program whether it worked. One that fails doesn't stop the others.
    pub fn apply(&mut self, plans: &[(&str, Vec<Action>)]) -> io::Result<Vec<io::Result<()>>> {
        ok("starting the change", unsafe { FwpmTransactionBegin0(self.handle, 0) })?;
        let (mut filters, mut routes) = (0, 0);
        let result = self.replace(plans, &mut filters, &mut routes);
        if result.is_ok() {
            ok("saving the change", unsafe { FwpmTransactionCommit0(self.handle) })?;
            self.used = (filters, routes);
        } else {
            unsafe { FwpmTransactionAbort0(self.handle) };
        }
        result
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.apply(&[]).map(|_| ())
    }

    fn replace(&mut self, plans: &[(&str, Vec<Action>)], filters: &mut u16, routes: &mut u16) -> io::Result<Vec<io::Result<()>>> {
        const NONE: [i32; 5] = [FWP_E_NOT_FOUND, FWP_E_CONDITION_NOT_FOUND, FWP_E_FILTER_NOT_FOUND, FWP_E_PROVIDER_CONTEXT_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND];
        let gone = |code: u32| if NONE.contains(&(code as i32)) { Ok(()) } else { ok("removing an old rule", code) };
        for n in 0..self.used.0 {
            gone(unsafe { FwpmFilterDeleteByKey0(self.handle, &id(FILTER, n)) })?;
        }
        for n in 0..self.used.1 {
            gone(unsafe { (self.delete)(self.handle, &id(ROUTE, n)) })?;
        }
        if plans.is_empty() {
            gone(unsafe { FwpmSubLayerDeleteByKey0(self.handle, &SUBLAYER) })?;
            return Ok(vec![]);
        }
        let name = FWPM_DISPLAY_DATA0 { name: w!("NetForge app routing") as _, description: null_mut() };
        let layer = FWPM_SUBLAYER0 { subLayerKey: SUBLAYER, displayData: name, weight: 0xff00, ..Default::default() };
        let code = unsafe { FwpmSubLayerAdd0(self.handle, &layer, null_mut()) };
        if code != FWP_E_ALREADY_EXISTS as u32 {
            ok("adding the group of rules", code)?;
        }
        let mut out = vec![];
        for (exe, actions) in plans {
            out.push(AppId::of(exe).and_then(|app| {
                // All of them, as the kill-switch counts most when the route failed.
                let results: Vec<_> = actions.iter().map(|a| self.act(&app, *a, filters, routes)).collect();
                results.into_iter().collect()
            }));
        }
        Ok(out)
    }

    fn act(&self, app: &AppId, action: Action, filters: &mut u16, routes: &mut u16) -> io::Result<()> {
        let program = when(FWPM_CONDITION_ALE_APP_ID, FWP_MATCH_EQUAL, FWP_BYTE_BLOB_TYPE, FWP_CONDITION_VALUE0_0 { byteBlob: app.0 });
        let outside = when(FWPM_CONDITION_FLAGS, FWP_MATCH_FLAGS_NONE_SET, FWP_UINT32, FWP_CONDITION_VALUE0_0 { uint32: FWP_CONDITION_FLAG_IS_LOOPBACK });
        let layers = |v6| if v6 { (FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6) } else { (FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4) };
        match action {
            Action::Block { v6 } => {
                let (out, inward) = layers(v6);
                self.block(out, &[program, outside], filters)?;
                self.block(inward, &[program, outside], filters)
            }
            Action::Only { v6, index } => {
                let mut luid = luid(index)?;
                let local = when(FWPM_CONDITION_IP_LOCAL_INTERFACE, FWP_MATCH_NOT_EQUAL, FWP_UINT64, FWP_CONDITION_VALUE0_0 { uint64: &mut luid });
                let (out, inward) = layers(v6);
                self.block(out, &[program, outside, local], filters)?;
                // A socket can have the address of one adapter and still leave through another.
                self.block(out, &[program, outside, FWPM_FILTER_CONDITION0 { fieldKey: FWPM_CONDITION_IP_NEXTHOP_INTERFACE, ..local }], filters)?;
                self.block(inward, &[program, outside, local], filters)
            }
            Action::Route { v6, index } => {
                let mut luid = luid(index)?;
                let to = FWPM_NETWORK_CONNECTION_POLICY_SETTING0 { r#type: FWP_NETWORK_CONNECTION_POLICY_NEXT_HOP_INTERFACE, value: FWP_VALUE0 { r#type: FWP_UINT64, Anonymous: FWP_VALUE0_0 { uint64: &mut luid } } };
                self.route(v6, program, &mut [to], routes)
            }
        }
    }

    fn block(&self, layer: GUID, conditions: &[FWPM_FILTER_CONDITION0], n: &mut u16) -> io::Result<()> {
        let filter = FWPM_FILTER0 {
            filterKey: id(FILTER, *n),
            displayData: FWPM_DISPLAY_DATA0 { name: w!("NetForge kill-switch") as _, description: null_mut() },
            // Nothing else may allow what this refuses.
            flags: FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT,
            layerKey: layer,
            subLayerKey: SUBLAYER,
            numFilterConditions: conditions.len() as u32,
            filterCondition: conditions.as_ptr() as _,
            action: FWPM_ACTION0 { r#type: FWP_ACTION_BLOCK, ..Default::default() },
            ..Default::default()
        };
        *n += 1;
        ok("adding the kill-switch", unsafe { FwpmFilterAdd0(self.handle, &filter, null_mut(), null_mut()) })
    }

    fn route(&self, v6: bool, program: FWPM_FILTER_CONDITION0, to: &mut [FWPM_NETWORK_CONNECTION_POLICY_SETTING0], n: &mut u16) -> io::Result<()> {
        // This PC itself must stay reachable. The loopback flag isn't set yet when Windows picks a route.
        let mut here4 = FWP_V4_ADDR_AND_MASK { addr: 0x7f00_0000, mask: 0xff00_0000 };
        let mut here6 = FWP_V6_ADDR_AND_MASK { addr: std::net::Ipv6Addr::LOCALHOST.octets(), prefixLength: 128 };
        let (kind, here) = if v6 { (FWP_V6_ADDR_MASK, FWP_CONDITION_VALUE0_0 { v6AddrMask: &mut here6 }) } else { (FWP_V4_ADDR_MASK, FWP_CONDITION_VALUE0_0 { v4AddrMask: &mut here4 }) };
        let conditions = [program, when(FWPM_CONDITION_IP_REMOTE_ADDRESS, FWP_MATCH_NOT_EQUAL, kind, here)];
        let mut settings = FWPM_NETWORK_CONNECTION_POLICY_SETTINGS0 { numSettings: to.len() as u32, settings: to.as_mut_ptr() };
        let policy = FWPM_PROVIDER_CONTEXT3 {
            providerContextKey: id(ROUTE, *n),
            displayData: FWPM_DISPLAY_DATA0 { name: w!("NetForge app routing") as _, description: null_mut() },
            r#type: FWPM_NETWORK_CONNECTION_POLICY_CONTEXT,
            Anonymous: FWPM_PROVIDER_CONTEXT3_0 { networkConnectionPolicy: &mut settings },
            ..Default::default()
        };
        *n += 1;
        let version = if v6 { FWP_IP_VERSION_V6 } else { FWP_IP_VERSION_V4 };
        ok("adding the route", unsafe { (self.add)(self.handle, &policy, version, 1000, conditions.len() as u32, conditions.as_ptr(), null()) })
    }
}

/// Lets this program hear routers that say a packet has died on its way, which the Windows firewall keeps back.
/// Nothing else gets in, and Windows removes it when this is dropped.
pub struct Ear(#[expect(dead_code)] Engine);

impl Ear {
    pub fn open() -> io::Result<Self> {
        const DIED: u16 = 11;
        let e = Engine::open(true)?;
        let me = AppId::of(&std::env::current_exe()?.to_string_lossy())?;
        let layer = FWPM_SUBLAYER0 { subLayerKey: id(3, 0), displayData: FWPM_DISPLAY_DATA0 { name: w!("NetForge router test") as _, description: null_mut() }, weight: 0xff01, ..Default::default() };
        ok("preparing the test", unsafe { FwpmSubLayerAdd0(e.handle, &layer, null_mut()) })?;
        let icmp = when(FWPM_CONDITION_IP_PROTOCOL, FWP_MATCH_EQUAL, FWP_UINT8, FWP_CONDITION_VALUE0_0 { uint8: 1 });
        // For ICMP, Windows keeps the type where the local port is otherwise.
        let died = when(FWPM_CONDITION_IP_LOCAL_PORT, FWP_MATCH_EQUAL, FWP_UINT16, FWP_CONDITION_VALUE0_0 { uint16: DIED });
        let program = when(FWPM_CONDITION_ALE_APP_ID, FWP_MATCH_EQUAL, FWP_BYTE_BLOB_TYPE, FWP_CONDITION_VALUE0_0 { byteBlob: me.0 });
        for (at, conditions) in [(FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4, &[icmp, died, program][..]), (FWPM_LAYER_INBOUND_ICMP_ERROR_V4, &[died])] {
            let filter = FWPM_FILTER0 {
                displayData: layer.displayData,
                flags: FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT,
                layerKey: at,
                subLayerKey: layer.subLayerKey,
                numFilterConditions: conditions.len() as u32,
                filterCondition: conditions.as_ptr() as _,
                action: FWPM_ACTION0 { r#type: FWP_ACTION_PERMIT, ..Default::default() },
                ..Default::default()
            };
            ok("preparing the test", unsafe { FwpmFilterAdd0(e.handle, &filter, null_mut(), null_mut()) })?;
        }
        Ok(Ear(e))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { FwpmEngineClose0(self.handle) };
    }
}

fn luid(index: u32) -> io::Result<u64> {
    let mut luid = Default::default();
    ok("finding the adapter", unsafe { ConvertInterfaceIndexToLuid(index, &mut luid) })?;
    Ok(unsafe { luid.Value })
}
