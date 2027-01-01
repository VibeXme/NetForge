//! The running programs, and their icons.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsString, c_void};
use std::mem::offset_of;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use serde::Serialize;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, ReleaseDC};
use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, EnumWindows, GetIconInfo, GetWindowTextLengthW, GetWindowThreadProcessId, ICONINFO, IsWindowVisible};
use windows_sys::core::BOOL;

use crate::rules::{check_path, is_program};
use crate::wide;

#[derive(Clone, Debug, Serialize)]
pub struct Program {
    pub path: String,
    /// Has a window, so the user probably knows it.
    pub window: bool,
    pub pids: Vec<u32>,
}

fn text(buffer: &[u16]) -> String {
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    OsString::from_wide(&buffer[..len]).to_string_lossy().into_owned()
}

/// Process id, its parent's, and file name of everything that runs.
fn processes() -> Vec<(u32, u32, String)> {
    let mut out = vec![];
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut p = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut p);
        while more != 0 {
            out.push((p.th32ProcessID, p.th32ParentProcessID, text(&p.szExeFile)));
            more = Process32NextW(snapshot, &mut p);
        }
        CloseHandle(snapshot);
    }
    out
}

fn path_of(id: u32) -> Option<String> {
    look(id).map(|p| p.0)
}

/// Its path, and when it started.
fn look(id: u32) -> Option<(String, u64)> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let (mut buffer, mut len) = ([0; 1024], 1024);
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len);
        let (mut start, mut rest) = (FILETIME::default(), [FILETIME::default(); 3]);
        let [exit, kernel, user] = &mut rest;
        GetProcessTimes(process, &mut start, exit, kernel, user);
        CloseHandle(process);
        (ok != 0).then(|| (text(&buffer[..len as usize]), (start.dwHighDateTime as u64) << 32 | start.dwLowDateTime as u64))
    }
}

/// The processes with a window, the one in front first.
fn shown() -> Vec<u32> {
    unsafe extern "system" fn note(window: HWND, list: LPARAM) -> BOOL {
        let mut id = 0;
        unsafe {
            if IsWindowVisible(window) != 0 && GetWindowTextLengthW(window) > 0 {
                GetWindowThreadProcessId(window, &mut id);
                (*(list as *mut Vec<u32>)).push(id);
            }
        }
        1
    }
    let mut list = Vec::<u32>::new();
    unsafe { EnumWindows(Some(note), &mut list as *mut _ as LPARAM) };
    list
}

pub(crate) fn allowed(path: &str, windows: &Path) -> bool {
    is_program(path) && check_path(path, windows).is_ok()
}

#[derive(Clone, Debug)]
pub struct Process {
    pub id: u32,
    pub parent: u32,
    pub path: String,
    pub start: u64,
}

/// Keeps what is known of running programs, so that only new ones have to be opened.
#[derive(Default)]
pub struct Watch(HashMap<u32, Process>);

impl Watch {
    /// A number that Windows gives to another program within half a second would be missed.
    pub fn update(&mut self) -> Vec<Process> {
        let mut old = std::mem::take(&mut self.0);
        for (id, parent, _) in processes() {
            let known = old.remove(&id).filter(|p| p.parent == parent);
            if let Some(p) = known.or_else(|| look(id).map(|(path, start)| Process { id, parent, path, start })) {
                self.0.insert(id, p);
            }
        }
        self.0.values().cloned().collect()
    }
}

/// How many connections each process has open, by process id.
pub fn sockets() -> HashMap<u32, u32> {
    /// Asks twice, as Windows first says how much room it needs. Each row ends with the process in the given place.
    fn count(out: &mut HashMap<u32, u32>, row: usize, pid: usize, ask: impl Fn(*mut c_void, &mut u32) -> u32) {
        let mut size = 0;
        ask(std::ptr::null_mut(), &mut size);
        // More may come in between.
        size += 4096;
        let mut buffer = vec![0u32; size as usize / 4];
        if ask(buffer.as_mut_ptr() as _, &mut size) == 0 {
            for r in buffer[1..].chunks_exact(row / 4).take(buffer[0] as usize) {
                *out.entry(r[pid / 4]).or_default() += 1;
            }
        }
    }
    let mut out = HashMap::new();
    unsafe {
        let tcp = |v: u16| move |p: *mut c_void, n: &mut u32| GetExtendedTcpTable(p, n, 0, v as u32, TCP_TABLE_OWNER_PID_ALL, 0);
        let udp = |v: u16| move |p: *mut c_void, n: &mut u32| GetExtendedUdpTable(p, n, 0, v as u32, UDP_TABLE_OWNER_PID, 0);
        count(&mut out, size_of::<MIB_TCPROW_OWNER_PID>(), offset_of!(MIB_TCPROW_OWNER_PID, dwOwningPid), tcp(AF_INET));
        count(&mut out, size_of::<MIB_TCP6ROW_OWNER_PID>(), offset_of!(MIB_TCP6ROW_OWNER_PID, dwOwningPid), tcp(AF_INET6));
        count(&mut out, size_of::<MIB_UDPROW_OWNER_PID>(), offset_of!(MIB_UDPROW_OWNER_PID, dwOwningPid), udp(AF_INET));
        count(&mut out, size_of::<MIB_UDP6ROW_OWNER_PID>(), offset_of!(MIB_UDP6ROW_OWNER_PID, dwOwningPid), udp(AF_INET6));
    }
    out
}

/// The programs in a folder and below it, without following links.
pub fn inside(folder: &Path, windows: &Path) -> Vec<String> {
    const LEVELS: usize = 8;
    const ENTRIES: usize = 100_000;
    let (mut out, mut seen, mut todo) = (vec![], 0, vec![(folder.to_path_buf(), 0)]);
    while let Some((dir, level)) = todo.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            seen += 1;
            if seen > ENTRIES || out.len() >= 200 {
                return out;
            }
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() && level < LEVELS {
                todo.push((path, level + 1));
            } else if kind.is_file() && let Some(p) = path.to_str().filter(|p| allowed(p, windows)) {
                out.push(p.to_owned());
            }
        }
    }
    out
}

pub fn front(windows: &Path) -> Option<String> {
    shown().into_iter().filter_map(path_of).find(|p| allowed(p, windows))
}

/// Everything a rule could be made for, those with a window first.
pub fn running(windows: &Path) -> Vec<Program> {
    let shown = shown();
    let mut all = BTreeMap::new();
    for (id, ..) in processes() {
        if let Some(path) = path_of(id).filter(|p| allowed(p, windows)) {
            let p = all.entry(path.to_lowercase()).or_insert(Program { path, window: false, pids: vec![] });
            p.window |= shown.contains(&id);
            p.pids.push(id);
        }
    }
    let name = |p: &Program| p.path.rsplit('\\').next().unwrap_or_default().to_lowercase();
    let mut out: Vec<_> = all.into_values().collect();
    out.sort_by_key(|p| (!p.window, name(p)));
    out
}

/// Which of these paths run now. Protected games may hide their path, so then the name has to do.
pub fn active<'a>(paths: &[&'a str]) -> Vec<&'a str> {
    let all = processes();
    let runs = |path: &str| {
        let name = path.rsplit('\\').next().unwrap_or_default();
        all.iter().any(|(id, _, n)| n.eq_ignore_ascii_case(name) && path_of(*id).is_none_or(|p| p.eq_ignore_ascii_case(path)))
    };
    paths.iter().copied().filter(|p| runs(p)).collect()
}

/// The anti-cheat system that came with a game, going by the folders beside it.
pub fn anti_cheat(exe: &str) -> Option<&'static str> {
    const MARKS: [(&str, &str); 4] = [("EasyAntiCheat", "Easy Anti-Cheat"), ("EasyAntiCheat_EOS", "Easy Anti-Cheat"), ("BattlEye", "BattlEye"), ("EAAntiCheat.GameServiceLauncher.exe", "EA AntiCheat")];
    let low = exe.to_lowercase();
    if ["valorant", "league of legends"].iter().any(|g| low.contains(&format!("\\riot games\\{g}\\"))) {
        return Some("Riot Vanguard");
    }
    // Unreal games keep the program three folders below.
    Path::new(exe).ancestors().skip(1).take(4).find_map(|dir| MARKS.iter().find(|(m, _)| dir.join(m).exists()).map(|m| m.1))
}

/// 32 by 32 dots, each as red, green, blue and opacity.
pub fn icon(path: &str) -> Option<Vec<u8>> {
    const SIDE: usize = 32;
    // Windows finds nothing when it is asked from two threads at once.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    unsafe {
        let mut info = SHFILEINFOW::default();
        // Without this the shell finds icons for some programs only.
        let com = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let found = SHGetFileInfoW(wide(path).as_ptr(), 0, &mut info, size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
        if com >= 0 {
            CoUninitialize();
        }
        if found == 0 || info.hIcon.is_null() {
            return None;
        }
        let mut parts = ICONINFO::default();
        let ok = GetIconInfo(info.hIcon, &mut parts);
        DestroyIcon(info.hIcon);
        if ok == 0 {
            return None;
        }
        let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: SIDE as i32, biHeight: -(SIDE as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..Default::default() };
        let mut bitmap = BITMAPINFO { bmiHeader: header, ..Default::default() };
        let mut dots = vec![0u8; SIDE * SIDE * 4];
        let screen = GetDC(std::ptr::null_mut());
        let lines = GetDIBits(screen, parts.hbmColor, 0, SIDE as u32, dots.as_mut_ptr() as _, &mut bitmap, DIB_RGB_COLORS);
        ReleaseDC(std::ptr::null_mut(), screen);
        DeleteObject(parts.hbmColor);
        DeleteObject(parts.hbmMask);
        if lines == 0 {
            return None;
        }
        // Old icons have no opacity at all, and would be invisible.
        let solid = dots.chunks(4).all(|d| d[3] == 0);
        for d in dots.chunks_mut(4) {
            d.swap(0, 2);
            if solid {
                d[3] = 255;
            }
        }
        Some(dots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_icons_side_by_side() {
        let all = [r"C:\Windows\explorer.exe", r"C:\Windows\regedit.exe", r"C:\Windows\notepad.exe", r"C:\Windows\System32\mspaint.exe", r"C:\Windows\System32\cmd.exe", r"C:\Windows\System32\mmc.exe"];
        let threads: Vec<_> = all.iter().filter(|p| Path::new(p).exists()).map(|p| std::thread::spawn(|| icon(p))).collect();
        let found: Vec<bool> = threads.into_iter().map(|t| t.join().unwrap().is_some_and(|d| d.chunks(4).any(|d| d[3] > 0))).collect();
        assert!(found.iter().all(|f| *f), "{found:?}");
    }

    #[test]
    fn sees_itself() {
        let _open = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), std::net::UdpSocket::bind("[::1]:0").unwrap());
        assert!(sockets()[&std::process::id()] >= 2);
        let me = std::env::current_exe().unwrap().to_str().unwrap().to_owned();
        assert!(running(Path::new(r"C:\Windows")).iter().any(|p| p.path.eq_ignore_ascii_case(&me)));
        assert!(!running(Path::new(&me[..2])).iter().any(|p| p.path.eq_ignore_ascii_case(&me)), "the filter does nothing");
        assert_eq!(active(&[&me, r"D:\not\running.exe", &format!(r"D:\x\{}", me.rsplit('\\').next().unwrap())]), [me.as_str()]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(r"Game\BattlEye")).unwrap();
        let exe = |p: &str| dir.path().join(p).to_str().unwrap().to_owned();
        assert_eq!(anti_cheat(&exe(r"Game\x\Binaries\Win64\x.exe")), Some("BattlEye"));
        assert_eq!(anti_cheat(&exe("tool.exe")), None);
        let i = icon(r"C:\Windows\explorer.exe").unwrap();
        assert!(i.len() == 4096 && i.chunks(4).any(|d| d[3] == 255 && d[..3] != [0, 0, 0]));
    }
}
