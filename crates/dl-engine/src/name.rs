//! Picks a safe file name.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use url::Url;

pub fn pick(disposition: Option<&str>, url: &Url) -> String {
    let named = disposition.and_then(from_header);
    let last = || url.path_segments().and_then(|mut s| s.next_back()).map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned());
    safe(&named.or_else(last).unwrap_or_default())
}

fn from_header(h: &str) -> Option<String> {
    let mut plain = None;
    for (key, value) in params(h) {
        if key.eq_ignore_ascii_case("filename*") {
            // RFC 5987: charset'language'percent-encoded. Only UTF-8 is used in practice.
            let mut parts = value.splitn(3, '\'');
            if parts.next().is_some_and(|c| c.eq_ignore_ascii_case("utf-8"))
                && let Some(v) = parts.nth(1) {
                    return Some(percent_decode_str(v).decode_utf8_lossy().into_owned());
                }
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(value);
        }
    }
    plain
}

/// Splits `attachment; a=b; c="d;e"` while respecting quotes.
fn params(h: &str) -> Vec<(String, String)> {
    let (mut parts, mut quoted, mut escaped) = (vec![String::new()], false, false);
    for c in h.chars() {
        match c {
            _ if escaped => {
                parts.last_mut().unwrap().push(c);
                escaped = false;
            }
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(String::new()),
            _ => parts.last_mut().unwrap().push(c),
        }
    }
    parts.iter().filter_map(|p| p.split_once('=')).map(|(k, v)| (k.trim().into(), v.trim().into())).collect()
}

/// A single file name that Windows accepts, whatever the server sent.
pub fn safe(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        // Direction marks can make "exe.jpg" out of "gpj.exe".
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return "download".into();
    }
    let (stem, ext) = split(clean);
    let device = stem.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = device.len() == 4 && (device.starts_with("COM") || device.starts_with("LPT")) && device.ends_with(|c: char| c.is_ascii_digit());
    let mark = if numbered || ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str()) { "_" } else { "" };
    // Windows allows 255, and ".part" and " (12)" have to fit too.
    let stem: String = stem.chars().take(120).collect();
    format!("{mark}{stem}{ext}")
}

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 12 => name.split_at(i),
        _ => (name, ""),
    }
}

pub fn part(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

/// The first of "a.zip", "a (1).zip" and so on for which `free` is true.
pub fn free(dir: &Path, name: &str, free: impl Fn(&Path) -> bool) -> PathBuf {
    let (stem, ext) = split(name);
    (0u32..).map(|n| dir.join(if n == 0 { name.to_owned() } else { format!("{stem} ({n}){ext}") })).find(|p| free(p)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let u = Url::parse("https://x.test/a/my%20file.zip?x=1").unwrap();
        for (header, want) in [
            (None, "my file.zip"),
            (Some("attachment; filename=\"a;b \\\"c\\\".txt\""), "a;b _c_.txt"),
            (Some("attachment; filename=old.txt; filename*=UTF-8''%E6%97%A5%20x.txt"), "日 x.txt"),
            (Some("attachment; filename=\"..\\\\..\\\\evil.exe\""), "evil.exe"),
            (Some("attachment; filename=../../evil.exe"), "evil.exe"),
            (Some("attachment; filename=\"a.txt:hidden\""), "a.txt_hidden"),
            (Some("attachment; filename=con.txt"), "_con.txt"),
            (Some("attachment; filename=\"x\u{202e}gpj.exe\""), "xgpj.exe"),
            (Some("attachment; filename=\"...\""), "download"),
            (Some("inline"), "my file.zip"),
        ] {
            assert_eq!(pick(header, &u), want, "{header:?}");
        }
        assert_eq!(pick(None, &Url::parse("https://x.test/").unwrap()), "download");
        assert!(safe(&"é".repeat(500)).len() < 250);
    }

    #[test]
    fn numbers_taken_names() {
        let p = free(Path::new("d"), "a.zip", |p| !["a.zip", "a (1).zip"].iter().any(|t| p.ends_with(t)));
        assert!(p.ends_with("a (2).zip"));
    }
}
