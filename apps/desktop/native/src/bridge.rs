//! The browser extension's way in.

use std::sync::{Arc, Mutex};

use dl_engine::{Found, Options, Request};
use ipc::install::Installer;
use ipc::server::{Call, Offer, serve};
use ipc::{Bridge, data_dir};
use serde_json::{Value, json};

use crate::gui::Gui;
use crate::{Answer, App, folder, text};

#[derive(Default)]
pub struct State {
    seen: Mutex<Option<Seen>>,
    problem: Mutex<Option<String>>,
}

#[derive(Clone)]
pub struct Seen {
    pub browser: &'static str,
    pub at: chrono::DateTime<chrono::Local>,
}

pub struct Status {
    pub installed: Vec<&'static str>,
    pub seen: Option<Seen>,
    pub problem: Option<String>,
    pub folder: String,
}

fn installer() -> Answer<Installer> {
    Ok(Installer::new(&data_dir().ok_or("Windows didn't say where app data goes")?))
}

fn host() -> Answer<std::path::PathBuf> {
    Ok(std::env::current_exe().map_err(text)?.with_file_name("netforge-host.exe"))
}

pub fn status(app: &App) -> Answer<Status> {
    let b = &app.bridge;
    let (seen, problem) = (b.seen.lock().unwrap().clone(), b.problem.lock().unwrap().clone());
    Ok(Status { installed: installer()?.installed(), seen, problem, folder: folder("extension").display().to_string() })
}

pub fn install(app: &App) -> Answer<Status> {
    installer()?.install(&host()?).map_err(text)?;
    status(app)
}

pub fn uninstall(app: &App) -> Answer<Status> {
    installer()?.uninstall().map_err(text)?;
    status(app)
}

pub fn show_extension() -> Answer<()> {
    opener::reveal(folder("extension").join("manifest.json")).map_err(text)
}

pub fn start(app: &Arc<App>) {
    if let Err(e) = app.post.rt.block_on(listen(app.clone())) {
        *app.bridge.problem.lock().unwrap() = Some(format!("The browser link couldn't start: {e}"));
    }
    // The app may have moved since the browsers were told.
    if let (Ok(i), Ok(host)) = (installer(), host())
        && !i.installed().is_empty()
    {
        let _ = i.install(&host);
    }
}

async fn listen(app: Arc<App>) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(text)?;
    let dir = data_dir().ok_or("Windows didn't say where app data goes")?;
    let bridge = Bridge::open(&dir, listener.local_addr().map_err(text)?.port()).map_err(text)?;
    let handler = Arc::new(move |call, agent: String| -> ipc::server::Reply {
        let app = app.clone();
        Box::pin(async move {
            *app.bridge.seen.lock().unwrap() = Some(Seen { browser: browser(&agent), at: chrono::Local::now() });
            app.post.tell(Gui::look_at_bridge);
            take(&app, call).await
        })
    });
    tokio::spawn(serve(listener, bridge.token, handler));
    Ok(())
}

/// Brave and others call themselves Chrome.
fn browser(agent: &str) -> &'static str {
    let names = [("Edg/", "Edge"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome or a browser based on it")];
    names.iter().find(|(mark, _)| agent.contains(mark)).map_or("a browser", |n| n.1)
}

async fn take(app: &App, call: Call) -> Result<Value, String> {
    match call {
        Call::Status => {
            let list = app.engine.list().await;
            let running = list.iter().filter(|v| v.state == dl_engine::State::Running).count();
            Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "running": running }))
        }
        Call::Inspect(offer) => {
            let found = app.engine.inspect(&offer.url, offer.headers()).await.map_err(text)?;
            serde_json::to_value(found).map_err(text)
        }
        Call::Add(offer) => {
            if offer.takeover {
                app.engine.same_file(&offer.url, offer.headers(), offer.size).await.map_err(text)?;
            }
            let headers = offer.headers();
            if !offer.takeover && offer.quality.is_none()
                && let Some(Found::Folder { files, .. }) = app.engine.folder(&offer.url, headers.clone()).await.map_err(text)?
            {
                return Ok(json!({ "count": app.engine.add_folder(files, headers).await.map_err(text)? }));
            }
            let Offer { url, filename, title, quality, folder, .. } = offer;
            let quality = quality.map(serde_json::from_value).transpose().map_err(text)?;
            let name = filename.filter(|n| !n.is_empty());
            let id = app.engine.add(Request { url, headers, options: Options { quality, title, name, folder, ..Default::default() } }).await.map_err(text)?;
            Ok(json!({ "id": id }))
        }
    }
}
