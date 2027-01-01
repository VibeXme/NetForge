//! Downloads files through every allowed adapter at once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use multi_nic::{Adapter, AdapterSource};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet, spawn_blocking};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

mod http;
mod limit;
mod links;
mod media;
mod name;
mod pace;
pub mod plan;
mod prefs;
mod proxy;
mod store;
mod swarm;

pub use media::{Page, Quality, Track};
pub use prefs::{AdapterPrefs, AppPrefs, Budget, Period};

use http::{Client, Probe, Target};
use limit::Limiter;
pub use pace::Pace;
use plan::{Board, Chunk, Lease};
use prefs::Usage;
use proxy::Proxy;
use store::{Saved, Store};

#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Network(String),
    #[error("the server answered with error {0}")]
    Status(u16),
    #[error("the file on the server changed during the download")]
    Changed,
    #[error("couldn't write the file: {0}")]
    Disk(String),
    #[error("couldn't save the download list: {0}")]
    Store(String),
    #[error("the file doesn't match the checksum, so it may be damaged or not the one you wanted")]
    Checksum,
    #[error("{0}")]
    Media(String),
    #[error("{0}")]
    Input(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Error::Store(e.to_string())
    }
}

fn disk(e: std::io::Error) -> Error {
    Error::Disk(e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Paused => "paused",
            State::Done => "done",
            State::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "queued" => State::Queued,
            "running" => State::Running,
            "done" => State::Done,
            "failed" => State::Failed,
            _ => State::Paused,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// The folder with yt-dlp, ffmpeg and aria2.
    pub tools: PathBuf,
    /// For each adapter.
    pub connections: usize,
    /// A download fails after this long without a single new byte.
    pub give_up: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config { tools: "tools".into(), connections: 4, give_up: Duration::from_secs(60) }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    /// Set for video and audio pages.
    pub quality: Option<Quality>,
    pub title: Option<String>,
    /// The browser's name for the file, which goes before the server's.
    pub name: Option<String>,
    /// Below the download folder, for files that belong together.
    pub folder: Option<String>,
    /// SHA-256 or MD5, in hex.
    pub checksum: Option<String>,
    /// Bytes per second; 0 means no cap.
    pub cap: u64,
    /// Whether to unpack it at the end; none follows the setting for all.
    pub extract: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub options: Options,
}

/// What is behind a link.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase", tag = "kind")]
pub enum Found {
    File { name: String, size: Option<u64> },
    Page(Page),
    Folder { name: String, files: Vec<Item> },
}

/// A file in a web folder.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub url: String,
    pub folder: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChunkView {
    pub done: u64,
    /// None while the length is unknown.
    pub size: Option<u64>,
    pub adapter: Option<String>,
    /// Connections on it now. Two means that they race for it.
    pub busy: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct Server {
    pub ranges: bool,
    pub etag: Option<String>,
    pub modified: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct View {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub path: Option<PathBuf>,
    pub size: Option<u64>,
    pub done: u64,
    pub bps: u64,
    /// Bits per second of each adapter.
    pub speeds: BTreeMap<String, u64>,
    /// What happens after the last byte: "checking" or "joining".
    pub stage: Option<&'static str>,
    pub options: Options,
    pub server: Option<Server>,
    pub state: State,
    pub error: Option<String>,
    pub chunks: Vec<ChunkView>,
}

struct Live {
    state: State,
    error: Option<String>,
    path: Option<PathBuf>,
    probe: Option<Probe>,
    board: Board,
    options: Options,
    stage: Option<&'static str>,
}

struct Job {
    id: i64,
    limiter: Arc<Limiter>,
    target: Target,
    live: Mutex<Live>,
    changed: Notify,
}

impl Job {
    fn saved(&self) -> Saved {
        let l = self.live.lock().unwrap();
        Saved {
            id: self.id,
            url: self.target.original.to_string(),
            headers: self.target.headers.clone(),
            options: l.options.clone(),
            state: l.state,
            error: l.error.clone(),
            path: l.path.clone(),
            probe: l.probe.clone(),
            chunks: l.board.chunks.clone(),
        }
    }
}

/// Gives the range back even if the connection's task is stopped.
struct Held<'a>(&'a Job, Lease);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.live.lock().unwrap().board.release(self.1);
        self.0.changed.notify_waiters();
    }
}

struct Inner {
    source: Arc<dyn AdapterSource>,
    tls: TlsConnector,
    store: Store,
    dir: PathBuf,
    config: Config,
    adapters: Mutex<HashMap<String, AdapterPrefs>>,
    app: Mutex<AppPrefs>,
    /// Adapters that a running game has for itself.
    reserved: Mutex<HashSet<String>>,
    paces: Mutex<HashMap<String, u64>>,
    usage: Mutex<Usage>,
    /// Adapters with bytes that the database doesn't know about.
    unsaved: Mutex<HashSet<String>>,
    limiters: Mutex<HashMap<String, Arc<Limiter>>>,
    /// For slow mode.
    everything: Arc<Limiter>,
    /// A download ended, so the next one may start.
    ended: Notify,
    /// Best recent speed of each adapter, to choose one for single streams.
    speeds: Mutex<HashMap<String, f64>>,
    /// Two downloads must not pick the same free name.
    naming: Mutex<()>,
}

type Running = BTreeMap<i64, (Arc<Job>, Option<JoinHandle<()>>)>;

pub struct Engine {
    inner: Arc<Inner>,
    /// Held while a download starts or stops, so that those can't overlap.
    jobs: Arc<tokio::sync::Mutex<Running>>,
    _queue: JoinSet<()>,
}

/// Starts waiting downloads, oldest first, while there is room.
fn start_waiting(inner: &Arc<Inner>, jobs: &mut Running) {
    let state = |job: &Job| job.live.lock().unwrap().state;
    let most = inner.app.lock().unwrap().running.max(1);
    let mut running = jobs.values().filter(|(j, _)| state(j) == State::Running).count();
    for (job, task) in jobs.values_mut() {
        if running >= most {
            break;
        }
        if state(job) == State::Queued {
            job.live.lock().unwrap().state = State::Running;
            *task = Some(tokio::spawn(run(inner.clone(), job.clone())));
            running += 1;
        }
    }
}

/// A file, or a folder with all that is in it.
fn files(path: &Path) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Ok(vec![(path.into(), meta.len())]);
    }
    let mut all = vec![];
    for entry in path.read_dir()? {
        all.extend(files(&entry?.path())?);
    }
    Ok(all)
}

impl Engine {
    /// Continues the downloads that were running last time.
    pub async fn open(source: Arc<dyn AdapterSource>, database: &Path, dir: &Path, config: Config) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(disk)?;
        let store = Store::open(database).await?;
        let (mut adapters, mut app) = (HashMap::new(), AppPrefs::default());
        for (key, value) in store.settings().await? {
            if key == "app" {
                app = serde_json::from_str(&value).unwrap_or_default();
            } else if let Some(id) = key.strip_prefix("adapter:") {
                adapters.insert(id.to_owned(), serde_json::from_str::<AdapterPrefs>(&value).unwrap_or_default());
            }
        }
        let mut usage = Usage::default();
        for (adapter, day, bytes) in store.usage().await? {
            if let Ok(day) = day.parse() {
                usage.add(&adapter, day, bytes as u64);
            }
        }
        let limiters = adapters.iter().map(|(id, p)| (id.clone(), Arc::new(Limiter::new(p.cap)))).collect();
        let saved = store.load().await?;
        let inner = Arc::new(Inner {
            source,
            tls: http::tls()?,
            store,
            dir: dir.into(),
            config,
            everything: Arc::new(Limiter::new(if app.slow { app.slow_rate } else { 0 })),
            adapters: Mutex::new(adapters),
            app: Mutex::new(app),
            reserved: Mutex::default(),
            paces: Mutex::default(),
            usage: Mutex::new(usage),
            unsaved: Mutex::default(),
            limiters: Mutex::new(limiters),
            ended: Notify::new(),
            speeds: Mutex::default(),
            naming: Mutex::default(),
        });
        let mut jobs = BTreeMap::new();
        for s in saved {
            let Ok(url) = Url::parse(&s.url) else { continue };
            let splits = s.probe.as_ref().is_some_and(|p| p.ranges);
            let state = if s.state == State::Running { State::Queued } else { s.state };
            let limiter = Arc::new(Limiter::new(s.options.cap));
            let live = Live { state, error: s.error, path: s.path, probe: s.probe, board: Board::new(s.chunks, splits), options: s.options, stage: None };
            let job = Arc::new(Job { id: s.id, limiter, target: Target::new(url, s.headers), live: Mutex::new(live), changed: Notify::new() });
            jobs.insert(s.id, (job, None));
        }
        start_waiting(&inner, &mut jobs);
        let jobs = Arc::new(tokio::sync::Mutex::new(jobs));
        let mut queue = JoinSet::new();
        let (i, j) = (inner.clone(), jobs.clone());
        queue.spawn(async move {
            loop {
                i.ended.notified().await;
                start_waiting(&i, &mut *j.lock().await);
            }
        });
        Ok(Engine { inner, jobs, _queue: queue })
    }

    pub async fn add(&self, mut request: Request) -> Result<i64> {
        let mut url = links::parse(&request.url)?;
        let options = &mut request.options;
        if let Some(sum) = &mut options.checksum {
            *sum = tidy_sum(sum)?;
        }
        options.folder = options.folder.as_deref().map(links::safe_folder).filter(|f| !f.is_empty());
        let mut torrent = None;
        if let Some((package, name)) = links::extension(&url) {
            url = package;
            options.name = Some(name);
            request.headers.clear();
        } else if !links::is_web(&url) {
            if let Ok(path) = url.to_file_path() {
                torrent = Some(std::fs::read(path).map_err(disk)?);
            }
            options.title = Some(links::title(&url));
            (options.name, options.quality) = (None, None);
            request.headers.clear();
        }
        let mut jobs = self.jobs.lock().await;
        let id = self.inner.store.add(url.as_str(), &request.headers, &request.options).await?;
        if let Some(bytes) = torrent {
            let to = self.inner.torrent(id);
            std::fs::create_dir_all(to.parent().unwrap()).and_then(|_| std::fs::write(&to, bytes)).map_err(disk)?;
        }
        let limiter = Arc::new(Limiter::new(request.options.cap));
        let live = Live { state: State::Queued, error: None, path: None, probe: None, board: Board::new(vec![], false), options: request.options, stage: None };
        let job = Arc::new(Job { id, limiter, target: Target::new(url, request.headers), live: Mutex::new(live), changed: Notify::new() });
        jobs.insert(id, (job, None));
        start_waiting(&self.inner, &mut jobs);
        Ok(id)
    }

    /// Finds out whether a link is a file, or a page with something to watch.
    pub async fn inspect(&self, link: &str, headers: Vec<(String, String)>) -> Result<Found> {
        let url = links::parse(link)?;
        if let Some((_, name)) = links::extension(&url) {
            return Ok(Found::File { name, size: None });
        }
        if !links::is_web(&url) {
            return Ok(Found::File { name: links::title(&url), size: None });
        }
        if let Some(folder) = self.folder(link, headers.clone()).await? {
            return Ok(folder);
        }
        let (adapter, target, probe, file) = self.look(link, headers).await?;
        if let Some((name, size)) = file {
            return Ok(Found::File { name, size });
        }
        let limits = self.inner.limits(&adapter.id);
        let proxy = Proxy::start(self.inner.source.clone(), adapter, limits).await.map_err(|e| Error::Network(e.to_string()))?;
        match (media::inspect(&self.inner.config.tools, &proxy.url, &target).await, probe) {
            (Ok(page), _) => Ok(Found::Page(page)),
            // The server's own answer says more than yt-dlp's.
            (Err(_), Err(e)) => Err(e),
            (Err(e), Ok(_)) => Err(e),
        }
    }

    /// Everything in a folder that the server itself lists, or none if the link isn't one.
    pub async fn folder(&self, link: &str, headers: Vec<(String, String)>) -> Result<Option<Found>> {
        const PAGES: usize = 500;
        const FILES: usize = 5000;
        let url = links::parse(link)?;
        if !links::is_web(&url) || !url.path().ends_with('/') {
            return Ok(None);
        }
        let adapter = self.inner.allowed().into_iter().next().ok_or_else(|| self.inner.no_way())?;
        let mut client = self.inner.client(&adapter);
        let (mut root, mut list, mut open, mut seen) = (None, vec![], vec![url.clone()], HashSet::from([url.clone()]));
        while let Some(page) = open.pop() {
            let target = Target::new(page, headers.clone());
            let answer = http::whole(&mut client, &target).await;
            let text = match answer {
                Ok(r) => timeout(Duration::from_secs(30), http_body_util::Limited::new(r.into_body(), 8 << 20).collect()).await.ok().and_then(|b| b.ok()),
                Err(_) => None,
            };
            let text = text.map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned()).filter(|t| links::is_listing(t));
            let Some(text) = text else {
                if root.is_none() {
                    return Ok(None);
                }
                // Loading the rest without a word would look complete.
                return Err(Error::Input("a folder inside this one can't be read"));
            };
            let at = target.resolved.lock().unwrap().clone();
            let root = &*root.get_or_insert_with(|| at.clone());
            let (files, folders) = links::inside(&text, &at, root);
            list.extend(files.into_iter().map(|f| Item { folder: links::place(&f, root), url: f.into() }));
            open.extend(folders.into_iter().filter(|f| seen.insert(f.clone())));
            if list.len() > FILES || seen.len() > PAGES {
                return Err(Error::Input("this folder has more than 5000 files or 500 folders. Open one inside it"));
            }
        }
        let root = root.unwrap_or(url);
        Ok(Some(Found::Folder { name: links::place(&root, &root), files: list }))
    }

    /// Returns how many downloads that makes.
    pub async fn add_folder(&self, files: Vec<Item>, headers: Vec<(String, String)>) -> Result<usize> {
        let n = files.len();
        if n == 0 {
            return Err(Error::Input("this folder is empty"));
        }
        for Item { url, folder } in files {
            self.add(Request { url, headers: headers.clone(), options: Options { folder: Some(folder), ..Default::default() } }).await?;
        }
        Ok(n)
    }

    /// Checks that a link gives NetForge the same file as it gave the browser. Links that work
    /// only once, or only after a form, don't.
    pub async fn same_file(&self, link: &str, headers: Vec<(String, String)>, size: Option<u64>) -> Result<()> {
        let (_, _, probe, file) = self.look(link, headers).await?;
        probe?;
        match file {
            Some((_, got)) if size.is_none() || got.is_none() || size == got => Ok(()),
            _ => Err(Error::Input("the link gives something else than the browser got")),
        }
    }

    /// The server's first answer, and the file's name and size unless it is a page or a stream.
    #[allow(clippy::type_complexity, reason = "used right above only")]
    async fn look(&self, link: &str, headers: Vec<(String, String)>) -> Result<(Adapter, Target, Result<Probe>, Option<(String, Option<u64>)>)> {
        let url = links::parse(link)?;
        if !links::is_web(&url) {
            return Err(Error::Input("that isn't a web link"));
        }
        let adapter = self.inner.allowed().into_iter().next().ok_or_else(|| self.inner.no_way())?;
        let target = Target::new(url.clone(), headers);
        let probe = http::probe(&mut self.inner.client(&adapter), &target).await;
        let stream = |p: &str| p.ends_with(".m3u8") || p.ends_with(".mpd");
        let mut file = None;
        if let Ok(p) = &probe {
            let kind = p.kind.as_deref().unwrap_or_default().to_ascii_lowercase();
            let attached = p.disposition.as_deref().is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("attachment"));
            let page = ["text/html", "application/xhtml", "mpegurl", "dash+xml"].iter().any(|k| kind.contains(k)) || stream(url.path());
            if attached || !page {
                let name = name::pick(p.disposition.as_deref(), &target.resolved.lock().unwrap());
                file = Some((name, p.size));
            }
        }
        Ok((adapter, target, probe, file))
    }

    pub async fn pause(&self, id: i64) -> Result<()> {
        let mut jobs = self.jobs.lock().await;
        let Some((job, task)) = jobs.get_mut(&id) else { return Ok(()) };
        halt(task).await;
        {
            let mut l = job.live.lock().unwrap();
            if matches!(l.state, State::Running | State::Queued) {
                l.state = State::Paused;
            }
            l.stage = None;
        }
        self.inner.store.save(&job.saved()).await?;
        start_waiting(&self.inner, &mut jobs);
        Ok(())
    }

    pub async fn resume(&self, id: i64) -> Result<()> {
        let mut jobs = self.jobs.lock().await;
        let Some((job, task)) = jobs.get_mut(&id) else { return Ok(()) };
        {
            let mut l = job.live.lock().unwrap();
            if !matches!(l.state, State::Paused | State::Failed) {
                return Ok(());
            }
            l.state = State::Queued;
            l.error = None;
        }
        halt(task).await;
        self.inner.store.save(&job.saved()).await?;
        start_waiting(&self.inner, &mut jobs);
        Ok(())
    }

    /// Takes it off the list. An unfinished file is deleted, a finished one stays.
    pub async fn remove(&self, id: i64) -> Result<()> {
        let mut jobs = self.jobs.lock().await;
        let Some((job, mut task)) = jobs.remove(&id) else { return Ok(()) };
        halt(&mut task).await;
        self.inner.store.remove(id).await?;
        start_waiting(&self.inner, &mut jobs);
        let (done, path) = {
            let l = job.live.lock().unwrap();
            (l.state == State::Done, l.path.clone())
        };
        if done {
            return Ok(());
        }
        let parts = self.inner.parts(id);
        if parts.exists() {
            // yt-dlp's programs may take a moment to let go of their files.
            for _ in 0..20 {
                if std::fs::remove_dir_all(&parts).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        match path.map(|p| std::fs::remove_file(name::part(&p))) {
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(disk(e)),
            _ => Ok(()),
        }
    }

    /// Bytes per second; 0 means no cap.
    pub async fn set_cap(&self, id: i64, cap: u64) -> Result<()> {
        let jobs = self.jobs.lock().await;
        let Some((job, _)) = jobs.get(&id) else { return Ok(()) };
        job.limiter.set(cap);
        job.live.lock().unwrap().options.cap = cap;
        self.inner.store.save(&job.saved()).await
    }

    pub async fn set_extract(&self, id: i64, extract: Option<bool>) -> Result<()> {
        let jobs = self.jobs.lock().await;
        let Some((job, _)) = jobs.get(&id) else { return Ok(()) };
        job.live.lock().unwrap().options.extract = extract;
        self.inner.store.save(&job.saved()).await
    }

    pub async fn list(&self) -> Vec<View> {
        self.jobs.lock().await.values().map(|(job, _)| view(job)).collect()
    }

    /// Stops everything cleanly. What was running continues at the next start.
    pub async fn close(&self) -> Result<()> {
        for (job, task) in self.jobs.lock().await.values_mut() {
            halt(task).await;
            self.inner.store.save(&job.saved()).await?;
        }
        self.inner.save_usage().await
    }

    pub fn adapter_prefs(&self, id: &str) -> AdapterPrefs {
        self.inner.adapters.lock().unwrap().get(id).cloned().unwrap_or_default()
    }

    pub async fn set_adapter_prefs(&self, id: &str, mut prefs: AdapterPrefs) -> Result<()> {
        let hex = |c: &str| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
        if !prefs.color.is_empty() && !hex(&prefs.color) {
            return Err(Error::Input("that isn't a colour"));
        }
        prefs.nickname = prefs.nickname.trim().chars().take(40).collect();
        self.inner.store.set(&format!("adapter:{id}"), &prefs).await?;
        self.inner.limiter(id).set(lower(prefs.cap, self.inner.paces.lock().unwrap().get(id).copied().unwrap_or(0)));
        self.inner.adapters.lock().unwrap().insert(id.into(), prefs);
        Ok(())
    }

    /// A cap for now, on top of the adapter's own one; 0 means none.
    pub fn pace(&self, id: &str, cap: u64) {
        if self.inner.paces.lock().unwrap().insert(id.into(), cap) != Some(cap) {
            self.inner.limiter(id).set(lower(self.adapter_prefs(id).cap, cap));
        }
    }

    /// Downloads leave these adapters within a second, and wait if no other is left.
    pub fn reserve(&self, adapters: HashSet<String>) {
        *self.inner.reserved.lock().unwrap() = adapters;
    }

    /// Bytes that NetForge loaded through it in the current period.
    pub fn used(&self, id: &str, period: Period) -> u64 {
        self.inner.usage.lock().unwrap().within(id, period, prefs::today())
    }

    pub fn app_prefs(&self) -> AppPrefs {
        self.inner.app.lock().unwrap().clone()
    }

    pub async fn set_app_prefs(&self, mut prefs: AppPrefs) -> Result<()> {
        prefs.running = prefs.running.clamp(1, 20);
        prefs.slow_rate = prefs.slow_rate.max(10_000);
        self.inner.store.set("app", &prefs).await?;
        self.inner.everything.set(if prefs.slow { prefs.slow_rate } else { 0 });
        *self.inner.app.lock().unwrap() = prefs;
        start_waiting(&self.inner, &mut *self.jobs.lock().await);
        Ok(())
    }
}

/// Plain lower-case hex, whatever way the site showed it.
/// Of two caps, where 0 means none.
fn lower(a: u64, b: u64) -> u64 {
    if a == 0 || b == 0 { a.max(b) } else { a.min(b) }
}

fn tidy_sum(text: &str) -> Result<String> {
    let text = text.trim().to_ascii_lowercase();
    let hex = text.rsplit([':', '=']).next().unwrap_or_default().trim().to_owned();
    if matches!(hex.len(), 32 | 64) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err(Error::Input("a checksum has 64 characters (SHA-256) or 32 (MD5), 0-9 and a-f"))
    }
}

fn hash<D: sha2::Digest>(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let (mut file, mut d, mut block) = (File::open(path)?, D::new(), vec![0; 1 << 20]);
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            return Ok(d.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        d.update(&block[..n]);
    }
}

pub fn sha256(path: &Path) -> std::io::Result<String> {
    hash::<sha2::Sha256>(path)
}

/// Compares the finished file with the checksum, if there is one.
async fn check(job: &Job, path: PathBuf) -> Result<()> {
    let Some(want) = job.live.lock().unwrap().options.checksum.clone() else { return Ok(()) };
    job.live.lock().unwrap().stage = Some("checking");
    let md5 = want.len() == 32;
    let got = spawn_blocking(move || if md5 { hash::<md5::Md5>(&path) } else { sha256(&path) });
    if got.await.map_err(|e| Error::Disk(e.to_string()))?.map_err(disk)? == want { Ok(()) } else { Err(Error::Checksum) }
}

async fn halt(task: &mut Option<JoinHandle<()>>) {
    if let Some(t) = task.take() {
        t.abort();
        let _ = t.await;
    }
}

fn view(job: &Job) -> View {
    /// More would only cost time, as no screen can show them.
    const MOST: usize = 512;
    let l = job.live.lock().unwrap();
    let running = l.state == State::Running;
    let file = l.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    View {
        id: job.id,
        name: file.or_else(|| l.options.title.clone()).unwrap_or_else(|| job.target.original.to_string()),
        url: job.target.original.to_string(),
        path: l.path.clone(),
        // For videos it is yt-dlp's estimate of the streams so far, for torrents aria2's number.
        size: l.probe.as_ref().and_then(|p| p.size).or_else(|| {
            let known = !l.board.chunks.is_empty() && l.board.chunks.iter().all(|c| c.len != u64::MAX);
            known.then(|| l.board.chunks.iter().map(|c| c.len).sum())
        }),
        done: l.board.done(),
        bps: if running { (l.board.speeds.values().sum::<f64>() * 8.0) as u64 } else { 0 },
        speeds: l.board.speeds.iter().filter(|_| running).map(|(k, v)| (k.clone(), (v * 8.0) as u64)).collect(),
        stage: l.stage,
        options: l.options.clone(),
        server: l.probe.as_ref().map(|p| Server { ranges: p.ranges, etag: p.etag.clone(), modified: p.modified.clone() }),
        state: l.state,
        error: l.error.clone(),
        chunks: {
            let busy = l.board.busy();
            let step = l.board.chunks.len().div_ceil(MOST).max(1);
            let groups = l.board.chunks.chunks(step).zip(busy.chunks(step));
            let show = |(c, b): (&[Chunk], &[u8])| ChunkView {
                done: c.iter().map(|c| c.done).sum(),
                size: c[0].len.ne(&u64::MAX).then(|| c.iter().map(|c| c.len).sum()),
                adapter: c.iter().max_by_key(|c| c.done).and_then(|c| c.adapter.clone()),
                busy: b.iter().copied().max().unwrap_or(0),
            };
            groups.map(show).collect()
        },
    }
}

impl Inner {
    /// The adapters that may be used now, fastest first.
    fn allowed(&self) -> Vec<Adapter> {
        let mut list = self.usable();
        let reserved = self.reserved.lock().unwrap();
        list.retain(|a| !reserved.contains(&a.id));
        list
    }

    /// Only a running game keeps downloads from going on.
    fn yields(&self) -> bool {
        self.allowed().is_empty() && !self.usable().is_empty()
    }

    fn no_way(&self) -> Error {
        Error::Network(if self.yields() { "a game has the connection to itself" } else { "no connection is turned on and online" }.into())
    }

    /// Those that are online, turned on and within their budget.
    fn usable(&self) -> Vec<Adapter> {
        let mut list = self.source.list().unwrap_or_default();
        {
            let (prefs, usage, today) = (self.adapters.lock().unwrap(), self.usage.lock().unwrap(), prefs::today());
            let spent = |id: &str, b: &Budget| b.stop && usage.within(id, b.period, today) >= b.bytes;
            list.retain(|a| a.is_online() && prefs.get(&a.id).is_none_or(|p| p.enabled && !p.budget.as_ref().is_some_and(|b| spent(&a.id, b))));
        }
        let speeds = self.speeds.lock().unwrap();
        let speed = |a: &Adapter| speeds.get(&a.id).copied().unwrap_or(0.0);
        list.sort_by(|a, b| speed(b).total_cmp(&speed(a)).then(b.link_bps.cmp(&a.link_bps)));
        list
    }

    fn limiter(&self, adapter: &str) -> Arc<Limiter> {
        self.limiters.lock().unwrap().entry(adapter.into()).or_insert_with(|| Arc::new(Limiter::new(0))).clone()
    }

    /// The caps that hold for everything on this adapter.
    fn limits(&self, adapter: &str) -> Vec<Arc<Limiter>> {
        vec![self.limiter(adapter), self.everything.clone()]
    }

    fn used(&self, adapter: &str, bytes: u64) {
        self.usage.lock().unwrap().add(adapter, prefs::today(), bytes);
        let mut unsaved = self.unsaved.lock().unwrap();
        if !unsaved.contains(adapter) {
            unsaved.insert(adapter.into());
        }
    }

    async fn save_usage(&self) -> Result<()> {
        let day = prefs::today();
        let unsaved = std::mem::take(&mut *self.unsaved.lock().unwrap());
        for id in unsaved {
            let bytes = self.usage.lock().unwrap().on(&id, day);
            self.store.set_usage(&id, &day.to_string(), bytes).await?;
        }
        Ok(())
    }

    /// Where yt-dlp and aria2 keep the unfinished files of a download.
    fn parts(&self, id: i64) -> PathBuf {
        self.dir.join(format!(".netforge-{id}.part"))
    }

    /// There while the download is one of a torrent, whatever link led to it.
    fn torrent(&self, id: i64) -> PathBuf {
        self.parts(id).join("source.torrent")
    }

    fn place(&self, options: &Options) -> Result<PathBuf> {
        let dir = options.folder.as_ref().map_or_else(|| self.dir.clone(), |f| self.dir.join(f));
        std::fs::create_dir_all(&dir).map_err(disk)?;
        Ok(dir)
    }

    fn client(&self, adapter: &Adapter) -> Client {
        Client::new(self.source.clone(), self.tls.clone(), adapter.clone())
    }

    /// Flushes the file first: after a crash, the list may know too little but never too much.
    async fn save(&self, job: &Job, file: &Arc<File>) -> Result<()> {
        let saved = job.saved();
        let f = file.clone();
        spawn_blocking(move || f.sync_data()).await.map_err(|e| Error::Disk(e.to_string()))?.map_err(disk)?;
        self.store.save(&saved).await?;
        self.save_usage().await
    }
}

async fn run(inner: Arc<Inner>, job: Arc<Job>) {
    let mut changes = 0;
    let quality = job.live.lock().unwrap().options.quality;
    let result = loop {
        let end = match quality {
            Some(_) => watch(&inner, &job, quality).await,
            None if !links::is_web(&job.target.original) || inner.torrent(job.id).exists() => watch(&inner, &job, None).await,
            None => download(&inner, &job).await,
        };
        match end {
            Err(Error::Changed) if changes < 3 => {
                changes += 1;
                // Parts of two versions must never mix.
                let mut l = job.live.lock().unwrap();
                l.probe = None;
                l.board = Board::new(vec![], false);
            }
            r => break r,
        }
    };
    job.live.lock().unwrap().stage = None;
    if let Err(e) = result {
        let mut l = job.live.lock().unwrap();
        if matches!(e, Error::Checksum) {
            // Trying again has to load all of it again.
            l.board = Board::new(vec![], false);
            l.probe = None;
        }
        l.state = State::Failed;
        l.error = Some(e.to_string());
    }
    if let Err(e) = inner.store.save(&job.saved()).await {
        job.live.lock().unwrap().error.get_or_insert(e.to_string());
    }
    inner.ended.notify_one();
}

fn backoff(fails: u32) -> Duration {
    Duration::from_millis((250 << fails.min(6)).min(15_000))
}

/// Errors that trying again can't fix.
fn is_final(status: u16) -> bool {
    (400..500).contains(&status) && !matches!(status, 408 | 425 | 429)
}

async fn first_answer(inner: &Inner, job: &Job) -> Result<Probe> {
    let mut start = Instant::now();
    let mut last = inner.no_way();
    for fails in 0.. {
        for a in inner.allowed() {
            match http::probe(&mut inner.client(&a), &job.target).await {
                Ok(p) => return Ok(p),
                Err(Error::Status(s)) if is_final(s) => return Err(Error::Status(s)),
                Err(e) => last = e,
            }
        }
        if inner.yields() {
            start = Instant::now();
            job.live.lock().unwrap().stage = Some("game");
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        job.live.lock().unwrap().stage = None;
        if start.elapsed() > inner.config.give_up {
            break;
        }
        tokio::time::sleep(backoff(fails)).await;
    }
    Err(last)
}

/// Opens the unfinished file, and plans from the start if it isn't the one we left.
async fn prepare(inner: &Inner, job: &Job) -> Result<(Arc<File>, Probe)> {
    let known = job.live.lock().unwrap().probe.clone();
    let probe = match known {
        Some(p) => p,
        None => first_answer(inner, job).await?,
    };
    let mut l = job.live.lock().unwrap();
    let path = match &l.path {
        Some(p) => p.clone(),
        None => {
            let _one = inner.naming.lock().unwrap();
            let server = || name::pick(probe.disposition.as_deref(), &job.target.resolved.lock().unwrap());
            let wanted = l.options.name.as_deref().map_or_else(server, name::safe);
            let path = name::free(&inner.place(&l.options)?, &wanted, |p| !p.exists() && !name::part(p).exists());
            File::create_new(name::part(&path)).map_err(disk)?;
            path
        }
    };
    let file = File::options().write(true).create(true).truncate(false).open(name::part(&path)).map_err(disk)?;
    let length = file.metadata().map_err(disk)?.len();
    let planned = l.probe.is_some() && !l.board.chunks.is_empty();
    if !(planned && probe.ranges && Some(length) == probe.size) {
        l.board = match probe.size {
            Some(size) if probe.ranges => Board::striped(size),
            size => Board::single(size),
        };
        file.set_len(0).map_err(disk)?;
        // Claims the space now, so a full disk shows at once.
        file.set_len(probe.size.unwrap_or(0)).map_err(disk)?;
    }
    l.path = Some(path);
    l.probe = Some(probe.clone());
    Ok((Arc::new(file), probe))
}

async fn download(inner: &Arc<Inner>, job: &Arc<Job>) -> Result<()> {
    let (file, probe) = prepare(inner, job).await?;
    let trouble = Arc::new(Mutex::new(inner.no_way()));
    let mut workers: HashMap<String, (Adapter, JoinSet<Result<()>>)> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let (mut moved, mut progress, mut round) = (Instant::now(), u64::MAX, 0u32);
    inner.save(job, &file).await?;
    loop {
        if job.live.lock().unwrap().board.finished() {
            break;
        }
        tokio::select! {
            _ = tick.tick() => {}
            _ = job.changed.notified() => continue,
        }
        if round % 4 == 0 {
            let yields = inner.yields();
            job.live.lock().unwrap().stage = yields.then_some("game");
            if yields {
                moved = Instant::now();
            }
            let mut now = inner.allowed();
            if !probe.ranges {
                // Stay with the one that has started, if it is still there.
                let at = now.iter().position(|a| workers.contains_key(&a.id)).unwrap_or(0);
                now = now.into_iter().skip(at).take(1).collect();
            }
            // Stopping its connections hands their ranges to the other adapters.
            workers.retain(|id, (old, _)| now.iter().any(|a| a.id == *id && a.index == old.index && a.ipv4 == old.ipv4));
            for a in now {
                workers.entry(a.id.clone()).or_insert_with(|| {
                    let mut set = JoinSet::new();
                    for _ in 0..if probe.ranges { inner.config.connections } else { 1 } {
                        set.spawn(work(inner.clone(), inner.client(&a), job.clone(), file.clone(), probe.clone(), trouble.clone()));
                    }
                    (a, set)
                });
            }
        }
        round += 1;
        for (_, set) in workers.values_mut() {
            while let Some(r) = set.try_join_next() {
                r.map_err(|e| Error::Network(e.to_string()))??;
            }
        }
        let done = {
            let mut l = job.live.lock().unwrap();
            l.board.sample(0.25);
            inner.speeds.lock().unwrap().extend(l.board.speeds.iter().filter(|s| *s.1 > 0.0).map(|(k, v)| (k.clone(), *v)));
            l.board.done()
        };
        if done != progress {
            (progress, moved) = (done, Instant::now());
        } else if moved.elapsed() > inner.config.give_up {
            return Err(trouble.lock().unwrap().clone());
        }
        if round % 4 == 0 {
            inner.save(job, &file).await?;
        }
    }
    drop(workers);
    let f = file.clone();
    spawn_blocking(move || f.sync_all()).await.map_err(|e| Error::Disk(e.to_string()))?.map_err(disk)?;
    let size = job.live.lock().unwrap().board.done();
    if file.metadata().map_err(disk)?.len() != size {
        return Err(Error::Disk("the file has the wrong length".into()));
    }
    drop(file);
    let part = name::part(job.live.lock().unwrap().path.as_ref().unwrap());
    check(job, part.clone()).await?;
    if links::is_torrent(&job.live.lock().unwrap().path.as_ref().unwrap().to_string_lossy()) && std::fs::read(&part).map_err(disk)?.first() == Some(&b'd') {
        become_torrent(inner, job, &part)?;
        return watch(inner, job, None).await;
    }
    settle(inner, job, &part, size)
}

/// The link gave a torrent file, and what it describes is what the user wants.
fn become_torrent(inner: &Inner, job: &Job, file: &Path) -> Result<()> {
    let to = inner.torrent(job.id);
    std::fs::create_dir_all(to.parent().unwrap()).map_err(disk)?;
    let mut l = job.live.lock().unwrap();
    std::fs::rename(file, &to).map_err(disk)?;
    l.options.title = l.path.take().and_then(|p| Some(p.file_stem()?.to_string_lossy().into_owned()));
    (l.options.name, l.options.checksum, l.probe, l.board) = (None, None, None, Board::new(vec![], false));
    Ok(())
}

/// Gives the finished file or folder its real name. Not async, so a pause can't come between that and the new state.
fn settle(inner: &Inner, job: &Job, from: &Path, size: u64) -> Result<()> {
    let _one = inner.naming.lock().unwrap();
    let mut l = job.live.lock().unwrap();
    let own = l.path.clone();
    let file = own.as_deref().unwrap_or(from);
    // Streams often have names like "master", so the page's title is better. Only yt-dlp knows the type.
    let wanted = match &l.options.name {
        Some(n) if own.is_none() => format!("{n}.{}", file.extension().unwrap_or_default().to_string_lossy()),
        _ => file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
    };
    let to = name::free(&inner.place(&l.options)?, &name::safe(&wanted), |p| !p.exists() && (Some(p) == own.as_deref() || !name::part(p).exists()));
    std::fs::rename(from, &to).map_err(disk)?;
    for (file, _) in files(&to).unwrap_or_default() {
        mark_from_web(&file);
    }
    let unknown = Probe { size: None, ranges: false, etag: None, modified: None, disposition: None, kind: None };
    l.probe.get_or_insert(unknown).size = Some(size);
    l.path = Some(to);
    l.state = State::Done;
    Ok(())
}

/// A video or audio page, or without a quality a torrent or FTP file. Each try uses one adapter,
/// as many sites tie their links to one address, and aria2 doesn't say which one got the bytes.
async fn watch(inner: &Arc<Inner>, job: &Arc<Job>, quality: Option<Quality>) -> Result<()> {
    let dir = inner.parts(job.id);
    std::fs::create_dir_all(&dir).map_err(disk)?;
    let mut tried = HashSet::new();
    let mut last = inner.no_way();
    let mut start = Instant::now();
    loop {
        let yields = inner.yields();
        job.live.lock().unwrap().stage = yields.then_some("game");
        if yields {
            start = Instant::now();
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let Some(adapter) = inner.allowed().into_iter().find(|a| !tried.contains(&a.id)) else {
            if tried.is_empty() && start.elapsed() < inner.config.give_up {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            return Err(last);
        };
        tried.insert(adapter.id.clone());
        let end = match quality {
            Some(q) => watch_through(inner, job, q, &dir, &adapter).await,
            None => swarm_through(inner, job, &dir, &adapter).await,
        };
        match end {
            Ok(file) => {
                let size = files(&file).map_err(disk)?.iter().map(|f| f.1).sum();
                check(job, file.clone()).await?;
                settle(inner, job, &file, size)?;
                // Only leftovers of a finished download are in there now.
                let _ = std::fs::remove_dir_all(&dir);
                return Ok(());
            }
            // It had to make room for a game, and may go on later.
            Err(_) if inner.reserved.lock().unwrap().contains(&adapter.id) => {
                tried.remove(&adapter.id);
            }
            Err(e) => last = e,
        }
    }
}

async fn watch_through(inner: &Arc<Inner>, job: &Arc<Job>, quality: Quality, dir: &Path, adapter: &Adapter) -> Result<PathBuf> {
    let mut limits = inner.limits(&adapter.id);
    limits.push(job.limiter.clone());
    let proxy = Proxy::start(inner.source.clone(), adapter.clone(), limits).await.map_err(|e| Error::Network(e.to_string()))?;
    job.live.lock().unwrap().board = Board::new(vec![], false);
    let (mut streams, mut finished): (Vec<String>, _) = (vec![], None);
    let on = |e: media::Event| match e {
        media::Event::Finished(path) => finished = Some(path),
        media::Event::Stream { file, done, total } => {
            let i = streams.iter().position(|s| *s == file).unwrap_or_else(|| {
                streams.push(file);
                streams.len() - 1
            });
            let mut l = job.live.lock().unwrap();
            let start = l.board.chunks.get(i.wrapping_sub(1)).map_or(0, |c| c.start + c.len.min(1 << 50));
            let chunk = Chunk { start, len: total.unwrap_or(u64::MAX).max(done), done, adapter: Some(adapter.id.clone()) };
            if i < l.board.chunks.len() { l.board.chunks[i] = chunk } else { l.board.chunks.push(chunk) }
            l.stage = l.board.finished().then_some("joining");
        }
    };
    let watchdog = async {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let mut seen = 0;
        for round in 0..=u64::MAX {
            tick.tick().await;
            let now = proxy.received.load(std::sync::atomic::Ordering::Relaxed);
            inner.used(&adapter.id, now - seen);
            {
                let mut l = job.live.lock().unwrap();
                l.board.credit(&adapter.id, now - seen);
                l.board.sample(0.25);
            }
            seen = now;
            if round % 4 == 3 {
                inner.save_usage().await?;
                if !inner.allowed().iter().any(|a| a.id == adapter.id) {
                    return Err(Error::Network("the connection went away".into()));
                }
            }
        }
        Ok(())
    };
    tokio::select! {
        r = media::fetch(&inner.config.tools, &proxy.url, &job.target, quality, dir, on) => r?,
        r = watchdog => r?,
    }
    // Only a file that yt-dlp put in its own folder counts.
    finished.filter(|f| f.starts_with(dir) && f.is_file()).ok_or_else(|| Error::Media("yt-dlp finished without a file".into()))
}

async fn swarm_through(inner: &Arc<Inner>, job: &Arc<Job>, dir: &Path, adapter: &Adapter) -> Result<PathBuf> {
    let (data, torrent) = (dir.join("data"), inner.torrent(job.id));
    std::fs::create_dir_all(&data).map_err(disk)?;
    let ip: std::net::IpAddr = adapter.ipv4.first().map(|ip| (*ip).into()).or(adapter.ipv6.first().map(|ip| (*ip).into())).ok_or_else(|| inner.no_way())?;
    if !ip.is_loopback() && swarm::is_cut_off(ip).await {
        return Err(Error::Network("this connection can't reach the internet".into()));
    }
    let aria = swarm::Aria::start(&inner.config.tools, dir, &data, torrent.exists().then_some(&*torrent), job.target.original.as_str(), ip).await?;
    let mut limits = inner.limits(&adapter.id);
    limits.push(job.limiter.clone());
    let before = job.live.lock().unwrap().board.done();
    let (mut gid, mut seen, mut cap, mut moved) = (String::new(), 0, 0, Instant::now());
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    for round in 0..=u64::MAX {
        tick.tick().await;
        let wanted = limits.iter().fold(0, |c, l| lower(c, l.rate()));
        if wanted != cap {
            aria.limit(wanted).await?;
            cap = wanted;
        }
        if let Some(s) = aria.status().await? {
            if s.gid != gid {
                // What an earlier run has loaded is counted already.
                (gid, seen) = (s.gid, before.min(s.done));
            }
            let new = s.done.saturating_sub(seen);
            inner.used(&adapter.id, new);
            {
                let mut l = job.live.lock().unwrap();
                l.board.chunks = vec![Chunk { start: 0, len: s.total.unwrap_or(u64::MAX), done: s.done, adapter: Some(adapter.id.clone()) }];
                l.board.credit(&adapter.id, new);
                l.board.sample(0.5);
            }
            if s.done != seen {
                (seen, moved) = (s.done, Instant::now());
            }
            if let Some(file) = s.finished {
                inner.save_usage().await?;
                return Ok(file);
            }
            // People come and go, so this takes more patience than a server.
            if moved.elapsed() > inner.config.give_up * 5 {
                return Err(Error::Network(if s.torrent { "nobody who has this torrent is online now" } else { "the server stopped sending" }.into()));
            }
        }
        if round % 2 == 1 {
            inner.save_usage().await?;
            if !inner.allowed().iter().any(|a| a.id == adapter.id) {
                return Err(Error::Network("the connection went away".into()));
            }
        }
    }
    unreachable!()
}

/// Lets Windows warn before a downloaded program runs, as it does for browsers.
fn mark_from_web(path: &Path) {
    if cfg!(windows) {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        // Drives without this feature, such as FAT sticks, have nowhere to put it.
        let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// One connection: takes ranges until the file is complete.
async fn work(inner: Arc<Inner>, mut client: Client, job: Arc<Job>, file: Arc<File>, probe: Probe, trouble: Arc<Mutex<Error>>) -> Result<()> {
    let mut fails = 0;
    let mut limits = inner.limits(&client.adapter.id);
    limits.push(job.limiter.clone());
    loop {
        let lease = {
            let mut l = job.live.lock().unwrap();
            if l.board.finished() {
                return Ok(());
            }
            l.board.take(&client.adapter.id)
        };
        let Some(lease) = lease else {
            let _ = timeout(Duration::from_millis(250), job.changed.notified()).await;
            continue;
        };
        let result = {
            let _held = Held(&job, lease);
            fetch(&inner, &limits, &mut client, &job, &file, &probe, lease).await
        };
        match result {
            Ok(()) => fails = 0,
            Err(e @ (Error::Changed | Error::Disk(_))) => return Err(e),
            // A single stream starts from zero each time, so it can't go on for ever.
            Err(e) if !probe.ranges && fails >= 5 => return Err(e),
            Err(e) => {
                *trouble.lock().unwrap() = e;
                tokio::time::sleep(backoff(fails)).await;
                fails += 1;
            }
        }
    }
}

async fn fetch(inner: &Inner, limits: &[Arc<Limiter>], client: &mut Client, job: &Job, file: &Arc<File>, probe: &Probe, lease: Lease) -> Result<()> {
    const BLOCK: usize = 256 * 1024;
    const QUIET: Duration = Duration::from_secs(20);
    if !probe.ranges {
        job.live.lock().unwrap().board.restart(lease);
    }
    let (mut at, to) = job.live.lock().unwrap().board.range(lease);
    if at >= to {
        return Ok(());
    }
    let response = if probe.ranges { http::range(client, &job.target, probe, at, to).await? } else { http::whole(client, &job.target).await? };
    let mut body = response.into_body();
    let mut block = Vec::with_capacity(BLOCK);
    let mut flushed = Instant::now();
    loop {
        // Another connection may have finished this range, or taken part of it.
        let to = job.live.lock().unwrap().board.range(lease).1;
        let end = tokio::select! {
            frame = timeout(QUIET, body.frame()) => match frame {
                Ok(Some(Ok(f))) => {
                    if let Ok(data) = f.into_data() {
                        inner.used(&client.adapter.id, data.len() as u64);
                        limit::pass(limits, data.len() as u64).await;
                        block.extend_from_slice(&data);
                    }
                    None
                }
                Ok(None) => Some(Ok(())),
                Ok(Some(Err(e))) => Some(Err(Error::Network(e.to_string()))),
                Err(_) => Some(Err(Error::Network("the server stopped sending".into()))),
            },
            _ = job.changed.notified() => {
                let (from, to) = job.live.lock().unwrap().board.range(lease);
                if from >= to { return Ok(()) }
                continue;
            }
        };
        let room = (to.saturating_sub(at)).min(block.len() as u64);
        let full = at + room >= to;
        if room > 0 && (full || end.is_some() || block.len() >= BLOCK || flushed.elapsed() > Duration::from_millis(200)) {
            block.truncate(room as usize);
            let (f, data) = (file.clone(), std::mem::take(&mut block));
            block = spawn_blocking(move || write_at(&f, &data, at).map(|()| data)).await.map_err(|e| Error::Disk(e.to_string()))?.map_err(disk)?;
            block.clear();
            at += room;
            flushed = Instant::now();
            if job.live.lock().unwrap().board.wrote(lease, room) {
                job.changed.notify_waiters();
            }
        }
        if full {
            return Ok(());
        }
        match end {
            None => {}
            Some(Err(e)) => return Err(e),
            Some(Ok(())) if probe.size.is_none() => {
                job.live.lock().unwrap().board.ends_here(lease);
                job.changed.notify_waiters();
                return Ok(());
            }
            Some(Ok(())) => return Err(Error::Network("the server closed the connection early".into())),
        }
    }
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut at: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_write(data, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, at)
}
