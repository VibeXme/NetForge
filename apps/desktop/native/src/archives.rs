//! Unpacks, tests and packs in the background, one archive at a time.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use archiver::{Archiver, Create, Error, Extract, Listing, Place, Progress};

use crate::{Answer, App, text};

#[derive(Clone)]
pub enum Work {
    Extract(Extract),
    Test { archive: PathBuf },
    Create(Create),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    Waiting,
    Running,
    Done,
    Failed,
    /// Waits for a password.
    Locked,
}

struct Task {
    id: u64,
    work: Work,
    /// Started by a finished download, not by the user.
    auto: bool,
    /// Moves the archive to the Recycle Bin when nothing at all was wrong with it.
    recycle: bool,
    password: Option<String>,
    stage: Stage,
    progress: Arc<Progress>,
    note: String,
    made: Option<PathBuf>,
}

#[derive(Clone, PartialEq)]
pub struct TaskView {
    pub id: u64,
    pub kind: &'static str,
    /// The archive that is opened; none for a new one.
    pub archive: Option<PathBuf>,
    pub name: String,
    pub stage: Stage,
    pub percent: u8,
    pub note: String,
    pub made: bool,
}

#[derive(Default)]
struct Desk {
    tasks: Vec<Task>,
    last: u64,
    closed: bool,
}

struct Inner {
    archiver: Archiver,
    desk: Mutex<Desk>,
    wake: Condvar,
}

pub struct Archives {
    inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// Finished tasks that stay in the list.
const KEEP: usize = 30;

impl Archives {
    pub fn new(tools: &Path) -> Self {
        let inner = Arc::new(Inner { archiver: Archiver::new(tools), desk: Mutex::default(), wake: Condvar::new() });
        let worker = std::thread::spawn({ let inner = inner.clone(); move || inner.work() });
        Archives { inner, worker: Mutex::new(Some(worker)) }
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.inner.desk.lock().unwrap()
    }

    pub fn start(&self, work: Work, password: Option<String>, auto: bool, recycle: bool) -> u64 {
        let mut desk = self.desk();
        // The parts of a split archive arrive one after the other, but it is only unpacked once.
        if auto && let Some(t) = desk.tasks.iter().find(|t| matches!(t.stage, Stage::Waiting | Stage::Running) && first(&t.work).is_some() && first(&t.work) == first(&work)) {
            return t.id;
        }
        desk.last += 1;
        let id = desk.last;
        desk.tasks.push(Task { id, work, auto, recycle, password, stage: Stage::Waiting, progress: Arc::default(), note: String::new(), made: None });
        let spare = desk.tasks.iter().filter(|t| matches!(t.stage, Stage::Done | Stage::Failed)).count().saturating_sub(KEEP);
        for _ in 0..spare {
            let at = desk.tasks.iter().position(|t| matches!(t.stage, Stage::Done | Stage::Failed)).unwrap();
            desk.tasks.remove(at);
        }
        self.inner.wake.notify_one();
        id
    }

    pub fn again(&self, id: u64, password: Option<String>) {
        let mut desk = self.desk();
        if let Some(t) = desk.tasks.iter_mut().find(|t| t.id == id && matches!(t.stage, Stage::Locked | Stage::Failed)) {
            (t.stage, t.password) = (Stage::Waiting, password);
            self.inner.wake.notify_one();
        }
    }

    /// Ends a task that runs, and takes any other out of the list.
    pub fn dismiss(&self, id: u64) {
        let mut desk = self.desk();
        desk.tasks.iter().filter(|t| t.id == id).for_each(|t| t.progress.cancel());
        desk.tasks.retain(|t| t.id != id || t.stage == Stage::Running);
    }

    pub fn views(&self) -> Vec<TaskView> {
        let view = |t: &Task| {
            let (kind, archive, name) = match &t.work {
                Work::Extract(e) => ("extract", Some(&e.archive), e.archive.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                Work::Test { archive } => ("test", Some(archive), archive.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                Work::Create(c) => ("create", None, c.name.clone()),
            };
            TaskView { id: t.id, kind, archive: archive.cloned(), name, stage: t.stage, percent: t.progress.percent(), note: t.note.clone(), made: t.made.is_some() }
        };
        self.desk().tasks.iter().map(view).collect()
    }

    /// Stops the running one and waits until its half finished files are gone.
    pub fn close(&self) {
        {
            let mut desk = self.desk();
            desk.closed = true;
            desk.tasks.iter().for_each(|t| t.progress.cancel());
        }
        self.inner.wake.notify_one();
        if let Some(w) = self.worker.lock().unwrap().take() {
            let _ = w.join();
        }
    }
}

/// The first part of the archive that this opens.
fn first(work: &Work) -> Option<PathBuf> {
    match work {
        Work::Extract(Extract { archive, .. }) => archiver::volumes(archive).into_iter().next(),
        _ => None,
    }
}

impl Inner {
    fn work(&self) {
        loop {
            let (id, work, password, recycle, progress) = {
                let mut desk = self.desk.lock().unwrap();
                loop {
                    if desk.closed {
                        return;
                    }
                    if let Some(t) = desk.tasks.iter_mut().find(|t| t.stage == Stage::Waiting) {
                        (t.stage, t.progress) = (Stage::Running, Arc::default());
                        t.note.clear();
                        break (t.id, t.work.clone(), t.password.clone(), t.recycle, t.progress.clone());
                    }
                    desk = self.wake.wait(desk).unwrap();
                }
            };
            let result = self.run(&work, password.as_deref(), recycle, &progress);
            let mut desk = self.desk.lock().unwrap();
            let Some(at) = desk.tasks.iter().position(|t| t.id == id) else { continue };
            let t = &mut desk.tasks[at];
            (t.stage, t.note) = match result {
                Ok((made, note)) => {
                    (t.made, t.password) = (made, None);
                    (Stage::Done, note)
                }
                // The last part of a split archive starts this again.
                Err(Error::Missing) if t.auto => {
                    desk.tasks.remove(at);
                    continue;
                }
                Err(Error::Cancelled) => {
                    desk.tasks.remove(at);
                    continue;
                }
                Err(e @ Error::Locked { .. }) => (Stage::Locked, e.to_string()),
                Err(e) => (Stage::Failed, e.to_string()),
            };
        }
    }

    fn run(&self, work: &Work, password: Option<&str>, recycle: bool, progress: &Progress) -> archiver::Result<(Option<PathBuf>, String)> {
        match work {
            Work::Create(job) => self.archiver.create(job, password, progress).map(|p| (Some(p), "Packed".into())),
            Work::Test { archive } => {
                let clean = self.archiver.test(archive, password, progress)?;
                Ok((None, if clean { "No errors" } else { "No data is lost, but the archive isn't quite as it should be" }.into()))
            }
            Work::Extract(job) => {
                let done = self.archiver.extract(job, password, progress)?;
                let mut note = "Unpacked".to_owned();
                if done.links > 0 {
                    note += &format!(" without {} {}", done.links, if done.links == 1 { "link" } else { "links" });
                }
                if !done.clean {
                    note += ". 7-Zip noticed something odd, so look at the files";
                }
                // Some archives can't be freed in parts.
                let recycle = recycle || job.save_space && job.pick.is_empty();
                if done.freed {
                    note += ". The archive was freed along the way";
                } else if recycle && done.clean && done.links == 0 {
                    note += match archiver::recycle(&archiver::volumes(&job.archive)) {
                        Ok(()) => ". The archive is in the Recycle Bin",
                        Err(_) => ". The archive couldn't be moved to the Recycle Bin",
                    };
                }
                Ok((Some(done.path), note))
            }
        }
    }
}

/// Notices downloads that finish while NetForge runs. Those from before don't count.
#[derive(Default)]
pub struct Arrivals(Option<HashSet<i64>>);

impl Arrivals {
    pub fn update(&mut self, done: HashSet<i64>) -> Vec<i64> {
        let new = self.0.as_ref().map(|old| done.difference(old).copied().collect()).unwrap_or_default();
        self.0 = Some(done);
        new
    }
}

/// Unpacks finished downloads, where the user wants that.
pub fn arrived(app: &App, arrivals: &mut Arrivals, list: &[dl_engine::View]) {
    let done = |v: &&dl_engine::View| v.state == dl_engine::State::Done;
    let prefs = app.engine.app_prefs();
    for id in arrivals.update(list.iter().filter(done).map(|v| v.id).collect()) {
        let Some(v) = list.iter().find(|v| v.id == id) else { continue };
        let Some(path) = v.path.as_ref().filter(|p| archiver::is_archive(p)) else { continue };
        let more = list.iter().filter(|o| !done(o)).filter_map(|o| o.path.as_ref()).any(|p| archiver::together(p, path));
        if v.options.extract.unwrap_or(prefs.auto_extract) && !more && let Some(to) = path.parent() {
            let job = Extract { archive: path.clone(), to: to.into(), place: Place::Smart, pick: vec![], base: String::new(), save_space: prefs.save_space, batch: archiver::BATCH };
            app.archives.start(Work::Extract(job), None, true, prefs.delete_archives);
        }
    }
}

pub enum Opened {
    Listing(Listing),
    /// Even the names are encrypted. True when the password was wrong.
    Locked(bool),
}

pub async fn open(app: &App, archive: PathBuf, password: Option<String>) -> Answer<Opened> {
    let inner = app.archives.inner.clone();
    let found = tokio::task::spawn_blocking(move || inner.archiver.list(&archive, password.as_deref(), &Progress::default())).await.map_err(text)?;
    match found {
        Ok(l) => Ok(Opened::Listing(l)),
        Err(Error::Locked { wrong }) => Ok(Opened::Locked(wrong)),
        Err(e) => Err(text(e)),
    }
}

impl Archives {
    /// What a task made, in its folder.
    pub fn reveal(&self, id: u64) -> Answer<()> {
        let path = self.desk().tasks.iter().find(|t| t.id == id).and_then(|t| t.made.clone()).ok_or("it made no file")?;
        opener::reveal(path).map_err(text)
    }
}

#[derive(Clone)]
pub struct Source {
    pub path: PathBuf,
    pub folder: bool,
    pub archive: bool,
    pub size: u64,
}

/// What the user chose or dropped.
pub fn look_at(paths: Vec<PathBuf>) -> Vec<Source> {
    let look = |path: PathBuf| {
        let meta = path.metadata().ok()?;
        Some(Source { folder: meta.is_dir(), archive: meta.is_file() && archiver::is_archive(&path), size: if meta.is_dir() { 0 } else { meta.len() }, path })
    };
    paths.into_iter().filter_map(look).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_new_downloads_arrive() {
        let mut a = Arrivals::default();
        assert!(a.update([1, 2].into()).is_empty());
        assert_eq!(a.update([1, 2, 3].into()), [3]);
        assert!(a.update([2, 3].into()).is_empty());
    }

    #[test]
    fn packs_asks_for_the_password_and_unpacks() {
        let dir = std::env::temp_dir().join(format!("netforge-archives-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let archives = Archives::new(&Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap().join("tools"));
        let wait = |id: u64| loop {
            let stage = archives.views().into_iter().find(|t| t.id == id).map(|t| (t.stage, t.note));
            match stage {
                Some((Stage::Waiting | Stage::Running, _)) => std::thread::sleep(Duration::from_millis(20)),
                s => break s,
            }
        };
        let pack = Create { sources: vec![dir.join("a.txt")], dir: dir.clone(), name: "p".into(), format: archiver::Format::Seven, level: 1, threads: 0, volume: 0 };
        let id = archives.start(Work::Create(pack), Some("pass".into()), false, false);
        assert_eq!(wait(id).unwrap().0, Stage::Done);
        let job = |archive: &str| Work::Extract(Extract { archive: dir.join(archive), to: dir.join("out"), place: Place::Smart, pick: vec![], base: String::new(), save_space: false, batch: archiver::BATCH });
        let id = archives.start(job("p.7z"), None, false, false);
        assert_eq!(wait(id).unwrap().0, Stage::Locked);
        archives.again(id, Some("wrong".into()));
        assert_eq!(wait(id), Some((Stage::Locked, "That password is wrong.".into())));
        archives.again(id, Some("pass".into()));
        assert_eq!(wait(id).unwrap().0, Stage::Done);
        assert_eq!(std::fs::read(dir.join("out/a.txt")).unwrap(), b"hello");
        // The first part of a split archive alone says nothing when NetForge tried it by itself.
        std::fs::copy(dir.join("p.7z"), dir.join("whole")).unwrap();
        std::fs::write(dir.join("s.7z.001"), &std::fs::read(dir.join("whole")).unwrap()[..60]).unwrap();
        let id = archives.start(job("s.7z.001"), None, true, false);
        assert_eq!(wait(id), None);
        archives.close();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
