//! Installs the service. The app runs this part with administrator rights, after Windows has asked.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_service::service::{ServiceAccess, ServiceAction, ServiceActionType, ServiceDependency, ServiceErrorControl, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceType};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW};
use windows_sys::w;

use crate::enforce::{MARKS, METRICS};
use crate::metric::Metrics;
use crate::wfp::Engine;
use crate::{marks, traffic, wide};

pub const SERVICE: &str = "netforge-router";

fn service(e: windows_service::Error) -> io::Error {
    match e {
        windows_service::Error::Winapi(e) => e,
        e => io::Error::other(e),
    }
}

/// Only administrators can write here, so nobody else can swap the service or its rules.
/// Windows is asked, as the user could change an environment variable.
pub fn folder() -> io::Result<PathBuf> {
    unsafe {
        let mut text = std::ptr::null_mut();
        let code = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut text);
        if code < 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let path = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(text, len)));
        CoTaskMemFree(text as _);
        Ok(path.join("NetForge"))
    }
}

pub fn windows() -> PathBuf {
    let mut text = [0; 300];
    let len = unsafe { GetSystemWindowsDirectoryW(text.as_mut_ptr(), text.len() as u32) } as usize;
    OsString::from_wide(&text[..len.min(text.len())]).into()
}

/// The identity of whoever runs this program.
pub fn user() -> io::Result<String> {
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        // Aligned for the structure at its start.
        let (mut info, mut len) = ([0u64; 32], 0);
        let ok = GetTokenInformation(token, TokenUser, info.as_mut_ptr() as _, size_of_val(&info) as u32, &mut len);
        let error = io::Error::last_os_error();
        CloseHandle(token);
        let mut text = std::ptr::null_mut();
        if ok == 0 {
            return Err(error);
        }
        if ConvertSidToStringSidW((*(info.as_ptr() as *const TOKEN_USER)).User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as _);
        Ok(sid)
    }
}

pub fn is_user(text: &str) -> bool {
    text.starts_with("S-1-") && text.len() < 190 && text[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// Whether the service exists, running or not.
pub fn installed() -> bool {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).is_ok_and(|m| m.open_service(SERVICE, ServiceAccess::QUERY_STATUS).is_ok())
}

/// Also replaces an older version. The rules stay.
pub fn install(user: &str) -> io::Result<()> {
    if !is_user(user) {
        return Err(io::Error::other("that isn't a Windows user"));
    }
    // Before anything changes, as older versions of Windows can't do this.
    Engine::open(true)?;
    remove(false)?;
    let dir = folder()?;
    std::fs::create_dir_all(&dir)?;
    let exe = dir.join("netforge-router.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE).map_err(service)?;
    let info = ServiceInfo {
        name: SERVICE.into(),
        display_name: "NetForge app routing".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec!["run".into(), user.into()],
        dependencies: vec![ServiceDependency::Service("BFE".into())],
        account_name: None,
        account_password: None,
    };
    let s = manager.create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS).map_err(service)?;
    s.set_description("Sends chosen programs through chosen network adapters, and marks their packets.").map_err(service)?;
    let again = ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(1) };
    let on_failure = ServiceFailureActions { reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)), reboot_msg: None, command: None, actions: Some(vec![again; 3]) };
    s.update_failure_actions(on_failure).map_err(service)?;
    s.start::<&str>(&[]).map_err(service)?;
    wait(|| Ok(s.query_status().map_err(service)?.current_state == ServiceState::Running))
}

pub fn uninstall() -> io::Result<()> {
    remove(true)
}

fn remove(everything: bool) -> io::Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(service)?;
    if let Ok(s) = manager.open_service(SERVICE, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE) {
        if s.query_status().map_err(service)?.current_state != ServiceState::Stopped {
            s.stop().map_err(service)?;
            wait(|| Ok(s.query_status().map_err(service)?.current_state == ServiceState::Stopped))?;
        }
        s.delete().map_err(service)?;
        drop(s);
        wait(|| Ok(manager.open_service(SERVICE, ServiceAccess::QUERY_STATUS).is_err()))?;
    }
    if everything {
        // The service does this when it stops, but not if it crashed.
        Engine::open(false)?.clear()?;
        drop(Metrics::open(folder()?.join(METRICS))?);
        marks::clean(&folder()?.join(MARKS))?;
        traffic::end()?;
        // By name, as the folder may get other things later.
        for file in ["netforge-router.exe", "rules.json", "rules.new"] {
            match std::fs::remove_file(folder()?.join(file)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        let _ = std::fs::remove_dir(folder()?);
    }
    Ok(())
}

fn wait(mut done: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let start = Instant::now();
    while !done()? {
        if start.elapsed() > Duration::from_secs(15) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the service didn't react in time"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Runs `exe` with administrator rights, if the user agrees, and waits for it.
pub fn elevate(exe: &Path, arguments: &str) -> io::Result<()> {
    if !exe.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is missing", exe.display())));
    }
    let (file, parameters) = (wide(exe), wide(arguments));
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: file.as_ptr(),
            lpParameters: parameters.as_ptr(),
            ..Default::default()
        };
        if ShellExecuteExW(&mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut code = 1;
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_this_pc() {
        assert!(is_user(&user().unwrap()) && !is_user("S-1-5)(A;;GA;;;WD") && !is_user("WD"));
        assert!(windows().join("System32").is_dir());
        assert!(folder().unwrap().parent().unwrap().is_dir());
    }
}
