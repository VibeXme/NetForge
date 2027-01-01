//! With the real 7-Zip from tools\.

use std::fs;
use std::path::{Path, PathBuf};

use archiver::*;

fn here() -> Archiver {
    Archiver::new(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools"))
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn p() -> Progress {
    Progress::default()
}

fn all(archive: &Path, to: &Path) -> Extract {
    Extract { archive: archive.into(), to: to.into(), place: Place::Smart, pick: vec![], base: String::new() }
}

/// A folder with odd names, and bytes that don't shrink.
fn sources(dir: &Path) -> PathBuf {
    let root = dir.join("My things");
    fs::create_dir_all(root.join("sub/empty")).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();
    fs::write(root.join("sub/日本 é [1].txt"), "x").unwrap();
    let mut n = 1u32;
    let noise: Vec<u8> = (0..400_000).map(|_| { n ^= n << 13; n ^= n >> 17; n ^= n << 5; n as u8 }).collect();
    fs::write(root.join("sub/noise.bin"), noise).unwrap();
    root
}

fn same(a: &Path, b: &Path) {
    for f in ["a.txt", "sub/日本 é [1].txt", "sub/noise.bin"] {
        assert!(fs::read(a.join(f)).unwrap() == fs::read(b.join(f)).unwrap(), "{f}");
    }
    assert!(b.join("sub/empty").is_dir());
}

/// No hidden folder may stay behind.
fn tidy(dir: &Path) {
    assert!(fs::read_dir(dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".netforge")));
}

#[test]
fn every_format_there_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = sources(dir.path());
    for (format, password, volume) in [
        (Format::Seven, None, 0), (Format::Seven, Some("pä ss"), 150_000), (Format::Zip, Some("p! ss"), 0), (Format::Zip, None, 150_000), (Format::TarZst, None, 0), (Format::TarGz, None, 0),
    ] {
        let job = Create { sources: vec![root.clone()], dir: dir.path().into(), name: "out v1.2".into(), format, level: 5, threads: 2, volume };
        let made = here().create(&job, password, &p()).unwrap_or_else(|e| panic!("{job:?}: {e}"));
        assert!(volumes(&made).len() >= if volume > 0 { 3 } else { 1 }, "{format:?}");
        let list = here().list(&made, password, &p()).unwrap();
        let big = list.entries.iter().find(|e| e.path.ends_with("noise.bin")).unwrap();
        assert!(big.size == Some(400_000) && !list.damaged && list.entries.iter().any(|e| e.folder), "{format:?}");
        assert!(here().test(&made, password, &p()).unwrap());
        let to = dir.path().join(format!("{format:?}{volume}"));
        let got = here().extract(&all(&made, &to), password, &p()).unwrap();
        assert!(got.clean && got.path == to.join("My things"), "{got:?}");
        same(&root, &got.path);
        // A second time it goes beside the first.
        assert_eq!(here().extract(&all(&made, &to), password, &p()).unwrap().path, to.join("My things (1)"));
        tidy(&to);
        if password.is_some() {
            assert!(matches!(here().extract(&all(&made, &to), None, &p()), Err(Error::Locked { wrong: false })), "{format:?}");
            assert!(matches!(here().extract(&all(&made, &to), Some("no"), &p()), Err(Error::Locked { wrong: true })), "{format:?}");
            tidy(&to);
        }
        for v in volumes(&made) {
            fs::remove_file(v).unwrap();
        }
    }
    tidy(dir.path());
}

#[test]
fn smart_folders_and_picks() {
    let dir = tempfile::tempdir().unwrap();
    let root = sources(dir.path());
    let job = Create { sources: vec![root.join("a.txt"), root.join("sub")], dir: dir.path().into(), name: "loose".into(), format: Format::Zip, level: 1, threads: 0, volume: 0 };
    let made = here().create(&job, None, &p()).unwrap();
    // A download from the web, whose mark has to reach every file.
    let mark = |f: &Path| PathBuf::from(format!("{}:Zone.Identifier", f.display()));
    fs::write(mark(&made), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let to = dir.path().join("to");
    let got = here().extract(&all(&made, &to), None, &p()).unwrap();
    assert_eq!(got.path, to.join("loose"));
    same(&root, &got.path);
    assert!(fs::read_to_string(mark(&got.path.join("sub/noise.bin"))).unwrap().contains("ZoneId=3"));

    let flat = Extract { place: Place::Here, ..all(&made, &dir.path().join("flat")) };
    here().extract(&flat, None, &p()).unwrap();
    same(&root, &dir.path().join("flat"));

    let some = Extract { pick: vec![r"sub\日本 é [1].txt".into(), r"sub\empty".into()], base: "sub".into(), ..all(&made, &dir.path().join("some")) };
    let got = here().extract(&some, None, &p()).unwrap();
    let mut names: Vec<_> = fs::read_dir(got.path).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["empty", "日本 é [1].txt"]);
}

#[test]
fn rar_with_password_and_parts() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(here().list(&data("locked.rar"), None, &p()), Err(Error::Locked { wrong: false })));
    assert!(matches!(here().list(&data("locked.rar"), Some("no"), &p()), Err(Error::Locked { wrong: true })));
    for (file, password) in [("locked.rar", Some("secret")), ("parts.part2.rar", None)] {
        let got = here().extract(&all(&data(file), dir.path()), password, &p()).unwrap();
        assert_eq!(fs::read(got.path.join("sub/big.bin")).unwrap().len(), 9000, "{file}");
    }
    for (kept, whole) in [(["parts.part1.rar", "parts.part3.rar"], false), (["parts.part1.rar", "parts.part2.rar"], false)] {
        let some = tempfile::tempdir().unwrap();
        for k in kept {
            fs::copy(data(k), some.path().join(k)).unwrap();
        }
        let r = here().extract(&all(&some.path().join(kept[0]), &some.path().join("to")), None, &p());
        assert!(matches!(r, Err(Error::Missing)) != whole, "{r:?}");
    }
}

#[test]
fn nothing_leaves_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    // A plain zip with one stored file, whose name is ours to choose.
    let zip = |name: &str| {
        let (n, mut z) = (name.len() as u16, vec![]);
        let common: Vec<u8> = [&[0u8; 4][..], &[0, 0, 0x21, 0x50], &0x8cdc1683u32.to_le_bytes(), &1u32.to_le_bytes(), &1u32.to_le_bytes(), &n.to_le_bytes(), &[0, 0]].concat();
        z.extend([b"PK\x03\x04\x14\x00".as_slice(), &common, name.as_bytes(), b"x"].concat());
        let at = z.len() as u32;
        z.extend([b"PK\x01\x02\x14\x00\x14\x00".as_slice(), &common, &[0; 14], name.as_bytes()].concat());
        let size = z.len() as u32 - at;
        z.extend([b"PK\x05\x06\0\0\0\0\x01\0\x01\0".as_slice(), &size.to_le_bytes(), &at.to_le_bytes(), &[0, 0]].concat());
        let path = dir.path().join("made.zip");
        fs::write(&path, z).unwrap();
        path
    };
    let to = dir.path().join("deep/to");
    for name in ["../evil.txt", "a/../../evil.txt", "/evil.txt", "C:/evil.txt", r"..\evil.txt"] {
        let r = here().extract(&all(&zip(name), &to), None, &p());
        assert!(matches!(&r, Err(Error::Other(e)) if e.contains("outside")), "{name}: {r:?}");
    }
    assert!(here().extract(&all(&zip("fine.txt"), &to), None, &p()).unwrap().clean);
    fs::write(dir.path().join("no.zip"), "hello").unwrap();
    assert!(here().extract(&all(&dir.path().join("no.zip"), &to), None, &p()).unwrap_err().to_string().contains("isn't an archive"));
    assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
}

#[test]
fn stops_when_told() {
    let dir = tempfile::tempdir().unwrap();
    let root = sources(dir.path());
    let stop = p();
    stop.cancel();
    for format in [Format::Seven, Format::TarZst] {
        let job = Create { sources: vec![root.clone()], dir: dir.path().into(), name: "x".into(), format, level: 9, threads: 1, volume: 0 };
        assert!(matches!(here().create(&job, None, &stop), Err(Error::Cancelled)));
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
