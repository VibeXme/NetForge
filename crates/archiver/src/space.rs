//! Unpacks without room for the archive and its files at once: the archive gives back the space of each part once that
//! part's files are safely on the disk.
//!
//! The freed parts become holes, so the archive's index stays in place and 7-Zip can open the rest at any time. A journal
//! in a stream of the archive says how far this came. Stopping at any point loses nothing: unpacking it again goes on.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use crate::{Archiver, Entry, Error, Extract, Extracted, Listing, Place, Progress, Result, list_file, name, other, room, secure, shift, stage, stream, volumes};

/// NTFS frees a hole in steps of this size.
const STEP: u64 = 65_536;

/// A volume, and bytes in it.
type Piece = (usize, Range<u64>);

/// What can only be unpacked together, and where its data is.
#[derive(Debug, Default)]
struct Unit {
    entries: Vec<usize>,
    size: u64,
    data: Vec<Piece>,
}

/// The first line of the journal says where the files go. Each later one holds the number of units that are done.
struct Journal(PathBuf);

impl Journal {
    fn read(&self) -> Option<(PathBuf, usize)> {
        let text = fs::read_to_string(&self.0).ok()?;
        // A line that was cut off by a power failure doesn't count.
        let mut lines = text.split_inclusive('\n').filter_map(|l| l.strip_suffix('\n'));
        let root = lines.next()?.into();
        Some((root, lines.filter_map(|l| l.parse().ok()).next_back().unwrap_or(0)))
    }

    fn add(&self, line: &str) -> io::Result<()> {
        let mut f = OpenOptions::new().create(true).append(true).open(&self.0)?;
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_all()
    }
}

fn journal(archive: &Path) -> Journal {
    Journal(stream(archive, "netforge"))
}

/// Whether a part of this archive is already unpacked and gone.
pub(crate) fn started(archive: &Path) -> bool {
    journal(archive).read().is_some()
}

/// None when this archive can't be freed in parts, and nothing was changed.
pub(crate) fn extract(a: &Archiver, archive: &Path, job: &Extract, listing: &Listing, password: Option<&str>, progress: &Progress) -> Result<Option<Extracted>> {
    let entries = &listing.entries;
    let parts = volumes(archive);
    let Some(units) = units(listing, &parts) else { return Ok(None) };
    let journal = journal(archive);
    let before = journal.read();
    let total: u64 = units.iter().map(|u| u.size).sum();
    let mut done = before.as_ref().map_or(0, |b| b.1);
    let batches = batches(&units, done, job.batch);
    if before.is_none() && batches.len() < 2 {
        return Ok(None);
    }
    let tops: HashSet<&str> = entries.iter().map(|e| e.path.split('\\').next().unwrap()).collect();
    let one = tops.iter().next().copied().filter(|_| tops.len() == 1);
    let to = std::path::absolute(&job.to)?;
    let root = match (&before, one) {
        (Some((root, _)), _) => root.clone(),
        (_, Some(top)) if top.contains(['<', '>', ':', '"', '|', '?', '*']) || top.ends_with(['.', ' ']) => return Ok(None),
        (_, Some(top)) => name::free(&to, top, "", |p| p.symlink_metadata().is_ok()),
        _ if job.place == Place::Smart => name::free(&to, &name::stem(archive), "", |p| p.symlink_metadata().is_ok()),
        _ if tops.iter().any(|t| to.join(t).symlink_metadata().is_ok()) => return Ok(None),
        _ => to.clone(),
    };
    if parts.iter().any(|p| sparse(p).is_err()) {
        return Ok(None);
    }
    let beside = root.ancestors().skip(1).find(|p| p.is_dir()).unwrap_or(&to);

    // shortcut: a drive that is mounted as a folder counts as its parent's, compare volume ids if that matters to somebody.
    let same_drive = archive.components().next() == root.components().next();
    if let Some(free) = room(beside) {
        let (mut used, mut need) = (0i128, 0i128);
        for b in &batches {
            used += units[b.clone()].iter().map(|u| i128::from(u.size)).sum::<i128>();
            need = need.max(used);
            if same_drive {
                used -= holes(&units[b.clone()]).iter().map(|(_, r)| i128::from((r.end - r.start).saturating_sub(STEP))).sum::<i128>();
            }
        }
        if need > free.into() {
            return other(format!("The disk has {} MB free. Even when the archive is freed along the way, this needs {} MB.", free / 1_000_000, need / 1_000_000));
        }
    }

    if before.is_none() {
        let Some(path) = root.to_str().filter(|p| !p.contains(['\r', '\n'])) else { return Ok(None) };
        journal.add(path)?;
    }
    let kept = |e: Error| match e {
        Error::Other(t) => Error::Other(format!("{t} Nothing is lost: the finished files are in {}, the rest is still in the archive. Extract it again to go on.", root.display())),
        e => e,
    };
    let unpack = |which: &[usize]| -> Result<()> {
        let stage = stage(beside)?;
        let list = list_file(which.iter().map(|&i| entries[i].path.as_str()))?;
        let (o, i) = (format!("-o{}", stage.path().display()), format!("-i@{}", list.display()));
        let clean = a.0.read(archive, &["x", "-y", "-snl-", &o, &i], password, progress).1?;
        if progress.cancelled() {
            return Err(Error::Cancelled);
        }
        // Only what is complete without any doubt may leave the archive.
        let wanted = which.iter().filter(|&&i| !entries[i].folder).fold((0, 0), |(n, s), &i| (n + 1, s + entries[i].size.unwrap_or(0)));
        if !clean || count(stage.path())? != wanted {
            return other("7-Zip didn't unpack every file.");
        }
        secure(stage.path(), &fs::read(stream(archive, "Zone.Identifier")).unwrap_or_default())?;
        place(&if let Some(top) = one { stage.path().join(top) } else { stage.path().into() }, &root)
    };
    let result = (|| {
        for b in batches {
            let size: u64 = units[b.clone()].iter().map(|u| u.size).sum();
            let past: u64 = units[..b.start].iter().map(|u| u.size).sum();
            progress.share(past, size, total);
            unpack(&units[b.clone()].iter().flat_map(|u| u.entries.iter().copied()).collect::<Vec<_>>())?;
            done = b.end;
            journal.add(&done.to_string())?;
            for (part, hole) in holes(&units[b]) {
                free(&parts[part], hole)?;
            }
        }
        // Empty folders, and empty files that have no data in the archive.
        let used: HashSet<usize> = units.iter().flat_map(|u| u.entries.iter().copied()).collect();
        let parents: HashSet<&str> = entries.iter().filter_map(|e| Some(e.path.rsplit_once('\\')?.0)).collect();
        let rest: Vec<usize> = (0..entries.len()).filter(|i| !used.contains(i) && !parents.contains(entries[*i].path.as_str())).collect();
        if rest.is_empty() { Ok(()) } else { unpack(&rest) }
    })();
    if let Err(e) = result {
        if done == 0 && before.is_none() {
            // Nothing was taken out of the archive yet.
            let _ = fs::remove_file(&journal.0);
        }
        return Err(if done > 0 { kept(e) } else { e });
    }
    // It is empty now. If another program still holds it, unpacking it again removes it.
    for p in &parts {
        let _ = fs::remove_file(p);
    }
    Ok(Some(Extracted { path: root, clean: true, links: 0, freed: true }))
}

/// Neighbours in groups of about this many bytes, as starting 7-Zip for each small file would take too long.
fn batches(units: &[Unit], from: usize, limit: u64) -> Vec<Range<usize>> {
    let (mut all, mut at, mut size) = (vec![], from, 0);
    for i in from..units.len() {
        size += units[i].size;
        if size >= limit || i + 1 == units.len() {
            all.push(at..i + 1);
            (at, size) = (i + 1, 0);
        }
    }
    all
}

/// The units' data, with neighbours joined, as a hole only frees whole steps.
fn holes(units: &[Unit]) -> Vec<Piece> {
    let mut all: Vec<Piece> = vec![];
    for (part, r) in units.iter().flat_map(|u| u.data.iter().cloned()) {
        match all.last_mut() {
            Some((p, last)) if *p == part && r.start <= last.end + STEP / 64 && r.start >= last.end => last.end = r.end,
            _ => all.push((part, r)),
        }
    }
    all
}

/// Sorts the files by their place in the archive. None when that isn't known for sure.
fn units(l: &Listing, parts: &[PathBuf]) -> Option<Vec<Unit>> {
    let mut names = HashSet::new();
    let odd = |e: &Entry| e.link || e.tied || e.path.contains([':', '"', '\r', '\n']) || e.path.split('\\').any(|p| matches!(p, "" | "."));
    if l.damaged || l.entries.iter().any(|e| odd(e) || !names.insert(e.path.to_lowercase())) {
        return None;
    }
    let files = || l.entries.iter().enumerate().filter(|(_, e)| !e.folder);
    let sizes: Vec<u64> = parts.iter().map(|p| Some(p.metadata().ok()?.len())).collect::<Option<_>>()?;
    let physical: u64 = l.head("Physical Size")?.parse().ok()?;
    // Parts like .001 are one archive that was cut into pieces.
    let joined = (parts.len() == 1 || parts[0].extension()? == "001") && sizes.iter().sum::<u64>() == physical && l.head("Offset").is_none();
    let mut units = vec![];
    match l.kind.as_str() {
        "zip" if joined => {
            let mut all: Vec<_> = files().map(|(i, e)| Some((e.offset?, e.packed?, i, e.size?))).collect::<Option<_>>()?;
            all.sort();
            for (k, &(at, packed, i, size)) in all.iter().enumerate() {
                // 30 bytes are the shortest header of a file. Files that share data can't be freed one by one.
                let end = at.checked_add(30)?.checked_add(packed)?;
                if end > all.get(k + 1).map_or(physical, |n| n.0) {
                    return None;
                }
                units.push(Unit { entries: vec![i], size, data: cut(at..end, &sizes) });
            }
        }
        "7z" if joined => {
            let mut blocks: BTreeMap<u64, (Vec<usize>, u64, u64)> = BTreeMap::new();
            for (i, e) in files() {
                let Some(b) = e.block else { if e.size == Some(0) { continue } else { return None } };
                let b = blocks.entry(b).or_default();
                b.0.push(i);
                b.1 = b.1.checked_add(e.size?)?;
                b.2 = b.2.checked_add(e.packed.unwrap_or(0))?;
            }
            // The blocks follow each other right after the first header.
            if blocks.values().map(|b| b.2).sum::<u64>() + l.head("Headers Size")?.parse::<u64>().ok()? != physical {
                return None;
            }
            let mut at = 32;
            for (entries, size, packed) in blocks.into_values() {
                units.push(Unit { entries, size, data: cut(at..at + packed, &sizes) });
                at += packed;
            }
        }
        "Rar5" if l.head("Solid") == Some("-") => {
            let found = rar(parts).ok()??;
            // Folders have a header too.
            let same = found.len() == l.entries.len() && l.entries.iter().zip(&found).all(|(e, d)| e.packed == Some(d.iter().map(|(_, r)| r.end - r.start).sum()));
            if !same {
                return None;
            }
            for ((i, e), data) in l.entries.iter().enumerate().zip(found).filter(|((_, e), _)| !e.folder) {
                units.push(Unit { entries: vec![i], size: e.size?, data });
            }
        }
        // shortcut: a compressed tar, a solid RAR and a 7z with one block are a single stream that has no safe place to stop,
        // so they need the full room. Freeing them from the front would need saved states of each decoder.
        _ => return None,
    }
    Some(units)
}

/// Turns a range of the joined archive into ranges of its parts. The very first bytes stay, as 7-Zip knows the format by them.
fn cut(r: Range<u64>, sizes: &[u64]) -> Vec<Piece> {
    let r = r.start.max(STEP)..r.end;
    let mut from = 0;
    let mut out = vec![];
    for (part, size) in sizes.iter().enumerate() {
        let (a, b) = (r.start.max(from), r.end.min(from + size));
        if a < b {
            out.push((part, a - from..b - from));
        }
        from += size;
    }
    out
}

/// Where each file's data is in the volumes of a RAR 5 archive. The headers between them stay, as 7-Zip walks along them.
fn rar(parts: &[PathBuf]) -> io::Result<Option<Vec<Vec<Piece>>>> {
    let mut files: Vec<Vec<Piece>> = vec![];
    for (part, path) in parts.iter().enumerate() {
        let (mut f, end) = (io::BufReader::new(File::open(path)?), path.metadata()?.len());
        let mut mark = [0; 8];
        f.read_exact(&mut mark)?;
        if mark != *b"Rar!\x1a\x07\x01\0" {
            return Ok(None);
        }
        loop {
            f.seek_relative(4)?;
            let length = number(&mut f)?;
            let data = f.stream_position()?.saturating_add(length);
            let (kind, flags) = (number(&mut f)?, number(&mut f)?);
            if flags & 1 != 0 {
                number(&mut f)?;
            }
            let size = if flags & 2 != 0 { number(&mut f)? } else { 0 };
            let Some(next) = data.checked_add(size).filter(|n| *n <= end) else { return Ok(None) };
            match kind {
                2 => {
                    // 8: goes on from the volume before.
                    if flags & 8 == 0 {
                        files.push(vec![]);
                    }
                    let Some(file) = files.last_mut() else { return Ok(None) };
                    if size > 0 {
                        file.push((part, data..next));
                    }
                }
                4 => return Ok(None),
                5 => break,
                _ => {}
            }
            f.seek(SeekFrom::Start(next))?;
        }
    }
    Ok(Some(files))
}

/// Seven bits in each byte, the lowest first.
fn number(f: &mut impl Read) -> io::Result<u64> {
    let mut n = 0;
    for shift in (0..63).step_by(7) {
        let mut b = [0];
        f.read_exact(&mut b)?;
        n |= u64::from(b[0] & 127) << shift;
        if b[0] < 128 {
            return Ok(n);
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn control(f: &File, code: u32, data: *const std::ffi::c_void, length: usize) -> io::Result<()> {
    let mut got = 0;
    let ok = unsafe { windows_sys::Win32::System::IO::DeviceIoControl(f.as_raw_handle(), code, data, length as u32, std::ptr::null_mut(), 0, &mut got, std::ptr::null_mut()) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Lets a file have holes. Fails on FAT and exFAT, which can't.
fn sparse(path: &Path) -> io::Result<()> {
    control(&OpenOptions::new().write(true).open(path)?, windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE, std::ptr::null(), 0)
}

/// Opens the file each time, as 7-Zip can't read it while it is open for writing.
fn free(path: &Path, r: Range<u64>) -> io::Result<()> {
    use windows_sys::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_ZERO_DATA};
    let hole = FILE_ZERO_DATA_INFORMATION { FileOffset: r.start as i64, BeyondFinalZero: r.end as i64 };
    control(&OpenOptions::new().write(true).open(path)?, FSCTL_SET_ZERO_DATA, (&raw const hole).cast(), size_of_val(&hole))
}

/// Files below this folder, and their bytes.
fn count(dir: &Path) -> io::Result<(usize, u64)> {
    let mut sum = (0, 0);
    for e in fs::read_dir(dir)? {
        let m = e?;
        let (n, s) = if m.file_type()?.is_dir() { count(&m.path())? } else { (1, m.metadata()?.len()) };
        sum = (sum.0 + n, sum.1 + s);
    }
    Ok(sum)
}

/// Moves everything over and makes sure that it is on the disk. A file that is there already stays.
fn place(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let (from, name) = { let e = e?; (e.path(), e.file_name()) };
        let mut to = to.join(&name);
        if from.is_dir() {
            place(&from, &to)?;
            continue;
        }
        if to.symlink_metadata().is_ok() {
            // Left from the time when this was stopped, right before the journal knew about it.
            if same(&from, &to)? {
                settle(&to)?;
                continue;
            }
            let ext = from.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            to = name::free(to.parent().unwrap(), &from.file_stem().unwrap().to_string_lossy(), &ext, |p| p.symlink_metadata().is_ok());
        }
        shift(&from, &to)?;
        settle(&to)?;
    }
    Ok(())
}

/// Writes the file to the disk itself, which needs the right to change it.
#[allow(clippy::permissions_set_readonly_false)]
fn settle(path: &Path) -> io::Result<()> {
    let old = path.metadata()?.permissions();
    if old.readonly() {
        let mut open = old.clone();
        open.set_readonly(false);
        fs::set_permissions(path, open)?;
    }
    // A virus scanner may hold a new file for a moment.
    let mut tries = 0;
    let file = loop {
        match OpenOptions::new().write(true).open(path) {
            Err(e) if tries < 20 && matches!(e.raw_os_error(), Some(5 | 32)) => tries += 1,
            r => break r?,
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    file.sync_all()?;
    if old.readonly() {
        fs::set_permissions(path, old)?;
    }
    Ok(())
}

fn same(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    loop {
        let n = a.read(&mut x)?;
        b.read_exact(&mut y[..n])?;
        if n == 0 || x[..n] != y[..n] {
            return Ok(n == 0);
        }
    }
}
