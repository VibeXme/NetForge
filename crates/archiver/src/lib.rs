//! Opens, tests and makes archives with 7-Zip as a separate program.
//!
//! Everything is unpacked into a hidden folder beside its destination and only moved out when it is complete.
//! So nothing half finished is left behind, and no existing file is ever replaced. `space` does this in parts, for disks
//! without room for the archive and its files at once.

mod name;
mod seven;
mod space;

use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use name::{is_archive, together, volumes};
pub use seven::Progress;
use seven::Seven;

#[derive(Debug)]
pub enum Error {
    /// It needs a password, or this one is wrong.
    Locked { wrong: bool },
    /// Another part of a split archive isn't there yet.
    Missing,
    Cancelled,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Locked { wrong: false } => f.write_str("This archive needs a password."),
            Error::Locked { wrong: true } => f.write_str("That password is wrong."),
            Error::Missing => f.write_str("A part of this archive is missing or cut short. Put all parts into one folder."),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Other(e) => f.write_str(e),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Other(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn other<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::Other(text.into()))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Entry {
    /// With `\` between folders, as 7-Zip shows it.
    pub path: String,
    pub folder: bool,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    pub crc: Option<String>,
    pub modified: Option<String>,
    pub encrypted: bool,
    pub link: bool,
    /// A copy of another entry, which has to be unpacked with it.
    #[serde(skip)]
    pub tied: bool,
    /// Where it starts in a ZIP, and its block in a 7z.
    #[serde(skip)]
    pub offset: Option<u64>,
    #[serde(skip)]
    pub block: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub kind: String,
    pub entries: Vec<Entry>,
    /// The list may be incomplete.
    pub damaged: bool,
    /// A part of it is already unpacked and gone. Extracting goes on with the rest.
    pub started: bool,
    /// What 7-Zip says about the archive itself.
    #[serde(skip)]
    head: String,
}

impl Listing {
    fn head(&self, key: &str) -> Option<&str> {
        self.head.lines().filter_map(|l| l.strip_prefix(key)?.strip_prefix(" = ")).next_back().map(str::trim)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// Straight into the folder.
    Here,
    /// Into a folder of its own, unless the archive already holds just one thing.
    Smart,
}

/// What to unpack.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Extract {
    pub archive: PathBuf,
    pub to: PathBuf,
    pub place: Place,
    /// Files and folders in the archive; all of them when empty.
    #[serde(default)]
    pub pick: Vec<String>,
    /// The folder in the archive that the picks are in. Its own path isn't repeated on the disk.
    #[serde(default)]
    pub base: String,
    /// Frees the archive bit by bit while it is unpacked, and removes it at the end. Only where its format allows that.
    #[serde(default)]
    pub save_space: bool,
    /// Bytes to unpack before the archive gives up their space.
    #[serde(default = "batch")]
    pub batch: u64,
}

fn batch() -> u64 {
    BATCH
}

pub const BATCH: u64 = 256_000_000;

#[derive(Debug)]
pub struct Extracted {
    /// The new file or folder, or the destination when there are several.
    pub path: PathBuf,
    /// 7-Zip found nothing wrong at all.
    pub clean: bool,
    /// Links in the archive. They could lead out of the folder, so they aren't made.
    pub links: usize,
    /// The archive is gone, as it was freed along the way.
    pub freed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Format {
    #[serde(rename = "7z")]
    Seven,
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "tar.zst")]
    TarZst,
    #[serde(rename = "tar.gz")]
    TarGz,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Create {
    pub sources: Vec<PathBuf>,
    pub dir: PathBuf,
    /// Without an extension.
    pub name: String,
    pub format: Format,
    /// 0 stores, 9 is the smallest.
    pub level: u8,
    /// 0 uses all processor threads.
    pub threads: u32,
    /// Bytes in each part; 0 makes one file.
    pub volume: u64,
}

pub struct Archiver(Seven);

impl Archiver {
    /// `tools` holds 7z.exe and 7z.dll.
    pub fn new(tools: &Path) -> Self {
        Archiver(Seven(tools.join("7z.exe")))
    }

    pub fn list(&self, archive: &Path, password: Option<&str>, progress: &Progress) -> Result<Listing> {
        let archive = open(archive)?;
        let (text, result) = self.0.read(&archive, &["l", "-slt"], password, progress);
        let listing = Listing { started: space::started(&archive), ..parse(&String::from_utf8_lossy(&text), &name::stem(&archive)) };
        match result {
            Ok(_) => Ok(listing),
            Err(Error::Other(_) | Error::Missing) if !listing.entries.is_empty() => Ok(Listing { damaged: true, ..listing }),
            Err(e) => Err(e),
        }
    }

    /// Reads everything and compares the checksums. False means that something is odd, but nothing is lost.
    pub fn test(&self, archive: &Path, password: Option<&str>, progress: &Progress) -> Result<bool> {
        let archive = open(archive)?;
        if space::started(&archive) {
            return other("A part of this archive is already unpacked and gone, so it can't be tested. Extract it to go on.");
        }
        self.0.read(&archive, &["t"], password, progress).1
    }

    pub fn extract(&self, job: &Extract, password: Option<&str>, progress: &Progress) -> Result<Extracted> {
        let archive = open(&job.archive)?;
        let listing = self.list(&archive, password, progress)?;
        if let Some(e) = listing.entries.iter().find(|e| leads_out(&e.path)) {
            return other(format!("This archive tries to write outside its folder, with \"{}\". NetForge didn't unpack it.", e.path));
        }
        let picked: Vec<&Entry> = listing.entries.iter().filter(|e| job.pick.is_empty() || job.pick.iter().any(|p| inside(&e.path, p))).collect();
        if picked.is_empty() {
            return other("There is nothing to unpack.");
        }
        if listing.started && !job.pick.is_empty() {
            return other("A part of this archive is already unpacked and gone. Extract all of it to go on.");
        }
        std::fs::create_dir_all(&job.to)?;
        if listing.started || job.save_space && job.pick.is_empty() {
            if let Some(done) = space::extract(self, &archive, job, &listing, password, progress)? {
                return Ok(done);
            }
            if listing.started {
                return other("This archive was partly unpacked, but it changed since then or its disk can't free it in parts.");
            }
        }
        let to = std::path::absolute(&job.to)?;
        let need: u64 = picked.iter().filter_map(|e| e.size).fold(0, u64::saturating_add);
        if let Some(room) = room(&to) && need > room {
            return other(format!("The disk has {} MB free, but this needs {} MB.", room / 1_000_000, need / 1_000_000));
        }
        let stage = stage(&to)?;
        // Links are left out, as a later entry could write through them.
        let mut arguments = vec!["x".to_owned(), "-y".into(), "-snl-".into(), format!("-o{}", stage.path().display())];
        let list = if job.pick.is_empty() { None } else { Some(list_file(job.pick.iter().map(String::as_str))?) };
        if let Some(l) = &list {
            arguments.push(format!("-i@{}", l.display()));
        }
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let clean = self.0.read(&archive, &arguments, password, progress).1?;
        secure(stage.path(), &std::fs::read(stream(&archive, "Zone.Identifier")).unwrap_or_default())?;
        if progress.cancelled() {
            return Err(Error::Cancelled);
        }

        let root = Some(stage.path().join(&job.base)).filter(|p| !job.base.is_empty() && !leads_out(&job.base) && p.is_dir()).unwrap_or(stage.path().into());
        let tops: Vec<PathBuf> = std::fs::read_dir(&root)?.map(|e| Ok(e?.path())).collect::<io::Result<_>>()?;
        let taken = |p: &Path| p.symlink_metadata().is_ok();
        let path = match &tops[..] {
            [] => return other("There is nothing to unpack."),
            [..] if tops.len() > 1 && job.place == Place::Smart => {
                let folder = name::free(&to, &name::stem(&archive), "", taken);
                std::fs::create_dir(&folder)?;
                for t in &tops {
                    shift(t, &folder.join(t.file_name().unwrap()))?;
                }
                folder
            }
            _ => {
                let mut last = to.clone();
                for t in &tops {
                    let (stem, ext) = if t.is_dir() { (t.file_name(), None) } else { (t.file_stem(), t.extension()) };
                    let ext = ext.map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                    last = name::free(&to, &stem.unwrap_or_default().to_string_lossy(), &ext, taken);
                    shift(t, &last)?;
                }
                if tops.len() == 1 { last } else { to }
            }
        };
        Ok(Extracted { path, clean: clean && !listing.damaged, links: picked.iter().filter(|e| e.link).count(), freed: false })
    }

    /// Returns the archive, or its first part.
    pub fn create(&self, job: &Create, password: Option<&str>, progress: &Progress) -> Result<PathBuf> {
        let tar = matches!(job.format, Format::TarZst | Format::TarGz);
        if tar && (password.is_some() || job.volume > 0) {
            return other("Only 7z and ZIP archives can have a password or several parts.");
        }
        if password.is_some_and(|p| p.is_empty() || p.contains(['\r', '\n'])) {
            return other("That password can't be used.");
        }
        if job.format == Format::Zip && password.is_some_and(|p| !p.bytes().all(|b| (b' '..=b'~').contains(&b))) {
            return other("A ZIP password can only have English letters, digits and common signs. 7z takes any password.");
        }
        if job.name.trim().is_empty() || job.name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || job.name.ends_with(['.', ' ']) {
            return other("That name can't be used for a file.");
        }
        let dir = std::path::absolute(&job.dir)?;
        let sources: Vec<PathBuf> = job.sources.iter().map(std::path::absolute).collect::<io::Result<_>>()?;
        if let Some(s) = sources.iter().find(|s| s.symlink_metadata().is_err()) {
            return other(format!("{} isn't there any more.", s.display()));
        }
        if sources.is_empty() || sources.iter().any(|s| dir.starts_with(s)) {
            return other("Choose a folder that isn't itself being packed.");
        }
        let level = job.level.min(9);
        let ext = match job.format { Format::Seven => ".7z", Format::Zip => ".zip", Format::TarZst => ".tar.zst", Format::TarGz => ".tar.gz" };
        let first = |p: &Path| PathBuf::from(format!("{}.001", p.display()));
        let out = name::free(&dir, &job.name, ext, |p| p.symlink_metadata().is_ok() || first(p).symlink_metadata().is_ok());
        let stage = stage(&dir)?;
        let made = stage.path().join(out.file_name().unwrap());
        let list = list_file(sources.iter().map(|s| s.to_str().unwrap_or_default()))?;
        let mut arguments = vec!["a".to_owned(), "-ssw".into(), format!("-i@{}", list.display())];
        let threads = if job.threads == 0 { std::thread::available_parallelism().map_or(1, |n| n.get() as u32) } else { job.threads };
        if tar {
            let file = std::fs::File::create_new(&made)?;
            let mut pack: Box<dyn Pack> = if job.format == Format::TarGz {
                Box::new(flate2::write::GzEncoder::new(file, flate2::Compression::new(level.into())))
            } else {
                let mut z = zstd::Encoder::new(file, [1, 2, 3, 3, 6, 6, 10, 14, 17, 19][level as usize])?;
                z.multithread(threads)?;
                Box::new(z)
            };
            arguments.extend(["-ttar", "-so", "tar"].map(String::from));
            self.0.pour(&arguments, &mut pack, progress)?;
            pack.end()?;
        } else {
            arguments.extend([format!("-mx={level}"), format!("-mmt={threads}")]);
            arguments.extend(if job.format == Format::Seven { ["-t7z", "-mhe=on"] } else { ["-tzip", "-mem=AES256"] }.map(String::from).into_iter().take(if password.is_some() { 2 } else { 1 }));
            if job.volume > 0 {
                arguments.push(format!("-v{}b", job.volume));
            }
            arguments.extend(["--".into(), made.display().to_string()]);
            self.0.write(&arguments, password, progress)?;
        }
        if progress.cancelled() {
            return Err(Error::Cancelled);
        }
        let parts: Vec<PathBuf> = std::fs::read_dir(stage.path())?.map(|e| Ok(e?.path())).collect::<io::Result<_>>()?;
        if let [one] = &parts[..] {
            shift(one, &out)?;
            return Ok(out);
        }
        for p in &parts {
            shift(p, &dir.join(p.file_name().unwrap()))?;
        }
        Ok(first(&out))
    }
}

/// An encoder that has to write its last bytes.
trait Pack: Write + Send {
    fn end(self: Box<Self>) -> io::Result<()>;
}

impl Pack for flate2::write::GzEncoder<std::fs::File> {
    fn end(self: Box<Self>) -> io::Result<()> {
        self.finish().map(|_| ())
    }
}

impl Pack for zstd::Encoder<'static, std::fs::File> {
    fn end(self: Box<Self>) -> io::Result<()> {
        self.finish().map(|_| ())
    }
}

/// The part to start from, with its full path, so that no name can look like an option.
fn open(archive: &Path) -> Result<PathBuf> {
    if !archive.is_file() {
        return other(format!("{} isn't there any more.", archive.display()));
    }
    Ok(std::path::absolute(&volumes(archive)[0])?)
}

fn leads_out(path: &str) -> bool {
    let drive = path.as_bytes().get(1) == Some(&b':') && matches!(path.as_bytes().get(2), None | Some(b'\\' | b'/'));
    drive || Path::new(path).components().any(|c| matches!(c, Component::ParentDir | Component::RootDir))
}

fn inside(path: &str, pick: &str) -> bool {
    path.strip_prefix(pick).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

fn stage(beside: &Path) -> io::Result<tempfile::TempDir> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let dir = tempfile::Builder::new().prefix(".netforge-").tempdir_in(beside)?;
    unsafe { SetFileAttributesW(wide(dir.path()).as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    Ok(dir)
}

/// Names go through a file, as a command line is too short for many of them.
fn list_file<'a>(names: impl Iterator<Item = &'a str>) -> Result<tempfile::TempPath> {
    let mut file = tempfile::NamedTempFile::new()?;
    for n in names {
        if n.is_empty() || n.contains(['\r', '\n', '"']) {
            return other("One of these names can't be used.");
        }
        writeln!(file, "{n}")?;
    }
    file.flush()?;
    Ok(file.into_temp_path())
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn room(dir: &Path) -> Option<u64> {
    let mut free = 0;
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide(dir).as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

fn stream(path: &Path, name: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(format!(":{name}"));
    p.into()
}

/// A last look at what 7-Zip made. Files from an archive that came from the web are marked like it,
/// so that Windows warns before one of them runs.
fn secure(dir: &Path, zone: &[u8]) -> Result<()> {
    const REPARSE_POINT: u32 = 0x400;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let (path, m) = (e.path(), e.metadata()?);
        if m.file_attributes() & REPARSE_POINT != 0 {
            return other("This archive holds a link that could lead out of its folder. NetForge didn't unpack it.");
        }
        if m.is_dir() {
            secure(&path, zone)?;
        } else if !zone.is_empty() {
            // Only NTFS can keep the mark.
            let _ = std::fs::write(stream(&path, "Zone.Identifier"), zone);
        }
    }
    Ok(())
}

/// Never replaces a file. A virus scanner may hold a new file for a moment.
fn shift(from: &Path, to: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (a, b) = (wide(from), wide(to));
    for round in 0.. {
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 {
            break;
        }
        let e = io::Error::last_os_error();
        if round == 20 || !matches!(e.raw_os_error(), Some(5 | 32)) {
            return other(format!("{} couldn't be put in place: {e}", to.display()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Moves files to the Recycle Bin.
pub fn recycle(files: &[PathBuf]) -> Result<()> {
    use windows_sys::Win32::UI::Shell::*;
    let mut names: Vec<u16> = files.iter().flat_map(|f| wide(f)).collect();
    names.push(0);
    let mut job: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    job.wFunc = FO_DELETE;
    job.pFrom = names.as_ptr();
    job.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as _;
    match unsafe { SHFileOperationW(&mut job) } {
        0 => Ok(()),
        e => other(format!("The archive couldn't be moved to the Recycle Bin (error {e}).")),
    }
}

/// Reads `7z l -slt`. `stem` names the only file of a format that keeps no name.
fn parse(text: &str, stem: &str) -> Listing {
    let (head, body) = text.split_once("\n----------").unwrap_or((text, ""));
    let kind = head.lines().filter_map(|l| l.strip_prefix("Type = ")).next_back().unwrap_or_default().trim().to_owned();
    let mut entries: Vec<Entry> = vec![];
    for line in body.lines() {
        let Some((key, value)) = line.split_once(" = ").or(line.strip_suffix(" =").map(|k| (k, ""))) else { continue };
        let value = value.trim_end();
        if key == "Path" {
            entries.push(Entry { path: if value.is_empty() { stem.into() } else { value.into() }, ..Default::default() });
            continue;
        }
        let Some(e) = entries.last_mut() else { continue };
        let some = || Some(value.to_owned()).filter(|v| !v.is_empty());
        match key {
            "Folder" => e.folder |= value == "+",
            "Attributes" => e.folder |= value.starts_with('D'),
            "Size" => e.size = value.parse().ok(),
            "Packed Size" => e.packed = value.parse().ok(),
            "CRC" => e.crc = some(),
            // Without the fractions of a second.
            "Modified" => e.modified = some().map(|v| v.chars().take(19).collect()),
            "Encrypted" => e.encrypted = value == "+",
            "Symbolic Link" => e.link |= !value.is_empty(),
            "Hard Link" | "Copy Link" => e.tied |= !value.is_empty(),
            "Offset" => e.offset = value.parse().ok(),
            "Block" => e.block = value.parse().ok(),
            _ => {}
        }
    }
    if entries.len() == 1 && body.lines().all(|l| !l.starts_with("Path = ")) {
        entries[0].path = stem.into();
    }
    Listing { kind, entries, damaged: false, started: false, head: head.into() }
}
