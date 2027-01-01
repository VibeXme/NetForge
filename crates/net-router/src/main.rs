//! `netforge-router`, the service behind App Routing.
//! `install <user>` and `uninstall` need administrator rights; Windows itself starts `run <user>`.
#![windows_subsystem = "windows"]

use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use net_router::core::Core;
use net_router::enforce::Windows;
use net_router::wfp::Policies;
use net_router::{link, setup, traffic};
use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(entry, run);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["install", user] => setup::install(user),
        ["uninstall"] => setup::uninstall(),
        ["run", user] if setup::is_user(user) => service_dispatcher::start(setup::SERVICE, entry).map_err(std::io::Error::other),
        _ => Err(std::io::Error::from_raw_os_error(87)), // ERROR_INVALID_PARAMETER
    };
    // The app turns this back into words.
    std::process::exit(result.err().map_or(0, |e| e.raw_os_error().unwrap_or(1)));
}

fn run(_: Vec<OsString>) {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let stop = Mutex::new(Some(stop));
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(s) = stop.lock().unwrap().take() {
                let _ = s.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(status) = service_control_handler::register(setup::SERVICE, handler) else { return };
    let tell = |state, accepted, code| {
        let _ = status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accepted,
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        });
    };
    let work = || -> std::io::Result<()> {
        let user = std::env::args().nth(2).unwrap_or_default();
        let _policies = Policies::on()?;
        traffic::end()?;
        let core = Core::open(Windows::open(false, &setup::folder()?)?, setup::folder()?.join("rules.json"), setup::windows())?;
        let hub = Arc::new(Mutex::new(link::Hub::new(core)));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        tell(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, 0);
        let result = runtime.block_on(async {
            tokio::select! {
                r = link::serve(link::PIPE, &user, hub.clone()) => r,
                _ = stopped => Ok(()),
            }
        });
        // After a failure the kill-switch stays until Windows has started the service again.
        if result.is_ok() { hub.lock().unwrap().core.stop() } else { result }
    };
    let code = work().err().map_or(0, |e| e.raw_os_error().unwrap_or(1) as u32);
    if code != 0 {
        // Ending without "stopped" is what makes Windows start it again.
        std::process::exit(code as i32);
    }
    tell(ServiceState::Stopped, ServiceControlAccept::empty(), 0);
}
