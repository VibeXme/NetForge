//! Which files are archives, and which of them belong together.

use std::path::{Path, PathBuf};

const KINDS: [&str; 18] = ["zip", "zipx", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "tbz", "xz", "txz", "zst", "tzst", "lzma", "cab", "iso", "z01"];
/// A tar inside one of these is opened in the same step.
const TARS: [&str; 10] = [".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tbz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar.lzma"];

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_lowercase()
}

pub fn is_archive(path: &Path) -> bool {
    let name = name(path);
    let kind = name.rsplit_once('.').is_some_and(|(stem, e)| !stem.is_empty() && KINDS.contains(&e));
    kind || part(&name).is_some_and(|p| p.1 > 1 || name.ends_with(".001"))
}

pub(crate) fn holds_tar(path: &Path) -> bool {
    TARS.iter().any(|t| name(path).ends_with(t))
}

/// "backup" for "backup.tar.gz", "backup.part1.rar" and "backup.7z.001".
pub(crate) fn stem(path: &Path) -> String {
    let full = path.file_name().unwrap_or_default().to_string_lossy();
    let mut s = &*full;
    while let Some((rest, e)) = s.rsplit_once('.') {
        let e = e.to_ascii_lowercase();
        let number = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        let volume = s.len() == full.len() && e.len() >= 3 && number(&e) || full.to_lowercase().ends_with(".rar") && e.strip_prefix("part").is_some_and(number);
        if rest.is_empty() || !(volume || KINDS.contains(&e.as_str())) {
            break;
        }
        s = rest;
    }
    // Windows drops these at the end of a folder's name.
    let s = s.trim_end_matches(['.', ' ']);
    if s.is_empty() { "archive".into() } else { s.into() }
}

/// What all parts of one split archive share, and this part's number. Takes a lowercase name.
fn part(name: &str) -> Option<(String, u32)> {
    let (rest, e) = name.rsplit_once('.')?;
    if e.len() >= 3 && let Ok(n) = e.parse() {
        return rest.rsplit_once('.').is_some_and(|(_, k)| KINDS.contains(&k)).then(|| (format!("{rest}.#"), n));
    }
    if e == "rar" && let Some((base, p)) = rest.rsplit_once(".part") && let Ok(n) = p.parse() {
        return Some((format!("{base}.part#.rar"), n));
    }
    if e == "rar" || e == "zip" {
        return Some((format!("{rest}.{e}#"), 1));
    }
    let kind = match e.chars().next()? { 'r' => "rar", 'z' => "zip", _ => return None };
    let n: u32 = (e.len() == 3).then(|| e[1..].parse().ok())??;
    Some((format!("{rest}.{kind}#"), n + 2))
}

/// Whether these are two parts of one split archive.
pub fn together(a: &Path, b: &Path) -> bool {
    a.parent() == b.parent() && part(&name(a)).zip(part(&name(b))).is_some_and(|(a, b)| a.0 == b.0)
}

/// All parts of this archive that are in its folder, the one to open first. Just the file itself when it isn't split.
pub fn volumes(path: &Path) -> Vec<PathBuf> {
    let Some((key, _)) = part(&name(path)) else { return vec![path.into()] };
    let all = path.parent().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten().map(|e| e.path());
    let mut found: Vec<_> = all.filter_map(|p| part(&name(&p)).filter(|(k, _)| *k == key).map(|(_, n)| (n, p))).collect();
    found.sort();
    if found.is_empty() { vec![path.into()] } else { found.into_iter().map(|f| f.1).collect() }
}

/// The first of "a", "a (1)" and so on that isn't taken. `taken` also gets the plain path.
pub(crate) fn free(dir: &Path, name: &str, ext: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    (0u32..).map(|n| dir.join(if n == 0 { format!("{name}{ext}") } else { format!("{name} ({n}){ext}") })).find(|p| !taken(p)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_archives() {
        for (name, yes, want) in [
            ("a.zip", true, "a"), ("My.File.v1.2.7z", true, "My.File.v1.2"), ("b.TAR.gz", true, "b"), ("c.part01.rar", true, "c"), ("d.7z.001", true, "d"), ("d.7z.002", true, "d"),
            ("e.r00", true, "e.r00"), ("movie.001", false, "movie"), ("x.part1.exe", false, "x.part1.exe"), ("a.docx", false, "a.docx"), (".zip", false, ".zip"), ("2024.zip", true, "2024"),
        ] {
            assert_eq!(is_archive(Path::new(name)), yes, "{name}");
            if yes { assert_eq!(stem(Path::new(name)), want, "{name}"); }
        }
    }

    #[test]
    fn finds_all_parts() {
        let dir = tempfile::tempdir().unwrap();
        let names = |p: &str| -> Vec<String> { volumes(&dir.path().join(p)).iter().map(|p| p.file_name().unwrap().to_str().unwrap().into()).collect() };
        for f in ["a.part2.rar", "a.part10.rar", "A.part1.rar", "b.7z.002", "b.7z.001", "c.r00", "c.rar", "c.r01", "ab.7z.001", "d.zip", "a.zip"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        assert_eq!(names("a.part10.rar"), ["A.part1.rar", "a.part2.rar", "a.part10.rar"]);
        assert_eq!(names("b.7z.002"), ["b.7z.001", "b.7z.002"]);
        assert_eq!(names("c.r01"), ["c.rar", "c.r00", "c.r01"]);
        assert_eq!(names("d.zip"), ["d.zip"]);
        assert_eq!(names("x.tar.gz"), ["x.tar.gz"]);
        assert!(together(Path::new("a.part1.rar"), Path::new("A.part2.rar")) && !together(Path::new("a.part1.rar"), Path::new("b.part2.rar")) && !together(Path::new("a.7z"), Path::new("a.7z")));
    }
}
