//! How numbers and names read in the window.

use std::cmp::Ordering;
use std::path::Path;

use dl_engine::Quality;
use eframe::egui::Color32;

use crate::AdapterView;

pub fn size(bytes: u64) -> String {
    let (mut n, mut unit) = (bytes as f64, 0);
    let units = ["B", "KB", "MB", "GB", "TB"];
    while n >= 1000.0 && unit < units.len() - 1 {
        (n, unit) = (n / 1000.0, unit + 1);
    }
    format!("{n:.*} {}", if unit < 2 { 0 } else { 1 }, units[unit])
}

/// From bits per second. Always MB/s, so that the eye compares numbers and not units.
pub fn speed(bps: u64) -> String {
    format!("{:.*} MB/s", if bps < 8_000_000 { 2 } else { 1 }, bps as f64 / 8e6)
}

pub fn link(bps: u64) -> String {
    match bps {
        0 => "unknown".into(),
        1_000_000_000.. => format!("{} Gbps", bps as f64 / 1e9),
        _ => format!("{:.0} Mbps", bps as f64 / 1e6),
    }
}

pub fn time(seconds: f64) -> String {
    let s = seconds.ceil() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

pub fn label(a: &AdapterView) -> &str {
    if a.prefs.nickname.is_empty() { &a.adapter.name } else { &a.prefs.nickname }
}

pub fn ping(ms: Option<f64>) -> String {
    ms.map_or("no ping".into(), |ms| format!("{ms:.0} ms"))
}

pub fn last(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// Of a program or a folder.
pub fn program_name(path: &str) -> &str {
    let name = last(path);
    if is_program(name) { &name[..name.len() - 4] } else { name }
}

pub fn is_program(path: &str) -> bool {
    path.len() > 4 && path.is_char_boundary(path.len() - 4) && path[path.len() - 4..].eq_ignore_ascii_case(".exe")
}

pub fn quality(q: Quality) -> String {
    match q {
        Quality::Best => "Best".into(),
        Quality::Audio => "Sound only, MP3".into(),
        Quality::Height(h) => format!("{h}p"),
    }
}

/// Up to four letters for a file's type.
pub fn kind(name: &str) -> String {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).filter(|e| (1..=5).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    ext.map_or("FILE".into(), |e| e[..e.len().min(4)].to_uppercase())
}

pub fn color(hex: &str) -> Color32 {
    Color32::from_hex(hex).unwrap_or(Color32::from_rgb(0x71, 0x76, 0x7f))
}

/// Lower is better; none when the letters don't all appear in order.
pub fn score(query: &str, text: &str) -> Option<usize> {
    let (query, text) = (query.trim().to_lowercase(), text.to_lowercase());
    if let Some(at) = text.find(&query) {
        return Some(at);
    }
    let (mut rest, mut gaps) = (text.chars(), 0);
    for c in query.chars().filter(|c| !c.is_whitespace()) {
        gaps += rest.by_ref().position(|t| t == c)?;
    }
    Some(1000 + gaps)
}

/// "Part 2" comes before "part 10".
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
        let (na, nb) = (digits(a), digits(b));
        if na > 0 && nb > 0 {
            let (x, y) = (a[..na].trim_start_matches('0'), b[..nb].trim_start_matches('0'));
            match x.len().cmp(&y.len()).then_with(|| x.cmp(y)) {
                Ordering::Equal => (a, b) = (&a[na..], &b[nb..]),
                other => return other,
            }
            continue;
        }
        let (mut ca, mut cb) = (a.chars(), b.chars());
        match (ca.next(), cb.next()) {
            (Some(x), Some(y)) => match x.to_lowercase().cmp(y.to_lowercase()) {
                Ordering::Equal => (a, b) = (ca.as_str(), cb.as_str()),
                other => return other,
            },
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_well() {
        assert_eq!([size(999), size(67_418_204), size(1_500)], ["999 B", "67.4 MB", "2 KB"]);
        assert_eq!([time(59.2), time(61.0), time(7260.0)], ["1m 00s", "1m 01s", "2h 01m"]);
        assert_eq!([speed(800_000), speed(80_000_000)], ["0.10 MB/s", "10.0 MB/s"]);
        assert_eq!([program_name(r"C:\a\Game.EXE"), program_name(r"D:\Games"), program_name("é.exe")], ["Game", "Games", "é"]);
        assert_eq!([kind("a.tar"), kind("a.torrent"), kind("no")], ["TAR", "FILE", "FILE"]);
    }

    #[test]
    fn finds_and_sorts() {
        assert!(score("set", "Go to Settings") < score("gts", "Go to Settings"));
        assert_eq!(score("xyz", "Go to Settings"), None);
        let mut v = ["part 10", "Part 2", "a", "part 02b"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["a", "Part 2", "part 02b", "part 10"]);
    }
}
