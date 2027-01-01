//! Links that stand for something else: extension stores, web folders, torrents on this PC.

use std::path::Path;

use percent_encoding::percent_decode_str;
use url::Url;

use crate::{Error, Result};

/// Accepts what people paste, also the path of a torrent file with or without quotes.
pub fn parse(text: &str) -> Result<Url> {
    let text = text.trim().trim_matches('"');
    let path = Path::new(text);
    if path.is_absolute() && is_torrent(text) && path.is_file() {
        return Url::from_file_path(path).map_err(|_| Error::Input("that isn't a link"));
    }
    let url = Url::parse(text).map_err(|_| Error::Input("that isn't a link"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        "magnet" if url.query_pairs().any(|(k, v)| k.starts_with("xt") && v.starts_with("urn:btih:")) => Ok(url),
        "magnet" => Err(Error::Input("that magnet link doesn't say which torrent it means")),
        "ftp" if url.path().ends_with('/') => Err(Error::Input("FTP folders don't work, only single files")),
        "ftp" => Ok(url),
        "file" if is_torrent(url.path()) => Ok(url),
        _ => Err(Error::Input("only http, https, ftp and magnet links work, and torrent files")),
    }
}

pub fn is_torrent(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".torrent")
}

pub fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn last(url: &Url) -> String {
    let part = url.path().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    percent_decode_str(part).decode_utf8_lossy().into_owned()
}

/// What to call it until the real name is known.
pub fn title(url: &Url) -> String {
    let named = url.query_pairs().find(|(k, _)| k == "dn").map(|(_, v)| v.into_owned());
    named.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| if url.scheme() == "magnet" { "Magnet link".into() } else { last(url) })
}

/// The package behind an extension's page in the stores of Chrome, Edge and Firefox, and a name for it.
pub fn extension(page: &Url) -> Option<(Url, String)> {
    let parts: Vec<&str> = page.path_segments()?.filter(|p| !p.is_empty()).collect();
    let after = |word: &str| parts.iter().position(|p| *p == word).map(|i| &parts[i + 1..]);
    let packed = |from: &str| {
        let rest = after("detail")?;
        let id = rest.iter().find(|p| p.len() == 32 && p.bytes().all(|b| (b'a'..=b'p').contains(&b)))?;
        let url = Url::parse(&from.replace("ID", id)).ok()?;
        Some((url, format!("{}.crx", percent_decode_str(rest[0]).decode_utf8_lossy())))
    };
    match page.host_str()? {
        "chromewebstore.google.com" | "chrome.google.com" => packed("https://clients2.google.com/service/update2/crx?response=redirect&prodversion=140.0.0.0&acceptformat=crx2,crx3&x=id%3DID%26uc"),
        "microsoftedge.microsoft.com" => packed("https://edge.microsoft.com/extensionwebstorebase/v1/crx?response=redirect&prodversion=140.0.0.0&x=id%3DID%26installsource%3Dondemand%26uc"),
        "addons.mozilla.org" => {
            let slug = after("addon")?.first()?;
            Some((Url::parse(&format!("https://addons.mozilla.org/firefox/downloads/latest/{slug}/latest.xpi")).ok()?, format!("{}.xpi", percent_decode_str(slug).decode_utf8_lossy())))
        }
        _ => None,
    }
}

/// Whether a page is a server's own list of a folder.
pub fn is_listing(html: &str) -> bool {
    let start: String = html.chars().take(4000).collect::<String>().to_ascii_lowercase();
    ["<title>index of", "<h1>index of", "<title>directory listing for"].iter().any(|m| start.contains(m))
}

/// The files and folders that a list names, as long as they are below `root`.
pub fn inside(html: &str, page: &Url, root: &Url) -> (Vec<Url>, Vec<Url>) {
    let (mut files, mut folders) = (vec![], vec![]);
    let lower = html.to_ascii_lowercase();
    for (at, _) in lower.match_indices("href=") {
        let rest = &html[at + 5..];
        let link = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next(),
            _ => rest.split([' ', '>', '\n']).next(),
        };
        let Some(mut url) = link.and_then(|l| page.join(&l.replace("&amp;", "&")).ok()) else { continue };
        url.set_fragment(None);
        // Links with a query only sort the list.
        if url.origin() != root.origin() || url.query().is_some() || !url.path().starts_with(root.path()) || url.path().len() <= page.path().len() {
            continue;
        }
        let list = if url.path().ends_with('/') { &mut folders } else { &mut files };
        if !list.contains(&url) {
            list.push(url);
        }
    }
    (files, folders)
}

/// The folder on this PC for a file below `root`, which starts with the name of `root`.
pub fn place(file: &Url, root: &Url) -> String {
    let name = Some(last(root)).filter(|n| !n.is_empty()).unwrap_or_else(|| root.host_str().unwrap_or("folder").into());
    let below = file.path().strip_prefix(root.path()).unwrap_or_default();
    let mut parts = vec![name];
    parts.extend(below.split('/').rev().skip(1).collect::<Vec<_>>().into_iter().rev().map(|p| percent_decode_str(p).decode_utf8_lossy().into_owned()));
    parts.join("/")
}

/// Safe parts only, so that nothing lands outside the download folder.
pub fn safe_folder(text: &str) -> String {
    text.split(['/', '\\']).filter(|p| !p.trim().is_empty()).take(20).map(crate::name::safe).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn what_counts_as_a_link() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        for good in ["https://a.test/x", "ftp://a.test/x.iso", &format!("magnet:?xt=urn:btih:{hash}&dn=A%20b")] {
            assert!(parse(good).is_ok(), "{good}");
        }
        for bad in ["hello", "javascript:alert(1)", "file:///C:/Windows/win.ini", "magnet:?dn=x", "ftp://a.test/dir/", r"C:\none.torrent"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(title(&url(&format!("magnet:?xt=urn:btih:{hash}&dn=A%20b"))), "A b");
        assert_eq!(title(&url("ftp://a.test/d/my%20x.iso")), "my x.iso");
    }

    #[test]
    fn store_pages() {
        let id = "cjpalhdlnbpafiamejdnhcphjbkeiagm";
        let (u, name) = extension(&url(&format!("https://chromewebstore.google.com/detail/ublock-origin/{id}?hl=en"))).unwrap();
        assert!(u.as_str().contains(&format!("id%3D{id}%26uc")) && name == "ublock-origin.crx");
        assert!(extension(&url(&format!("https://microsoftedge.microsoft.com/addons/detail/x/{id}"))).unwrap().0.as_str().starts_with("https://edge.microsoft.com/"));
        let (u, name) = extension(&url("https://addons.mozilla.org/en-US/firefox/addon/ublock-origin/")).unwrap();
        assert_eq!((u.path(), name.as_str()), ("/firefox/downloads/latest/ublock-origin/latest.xpi", "ublock-origin.xpi"));
        for other in ["https://chromewebstore.google.com/", "https://chromewebstore.google.com/detail/x/short", "https://a.test/detail/x/cjpalhdlnbpafiamejdnhcphjbkeiagm"] {
            assert!(extension(&url(other)).is_none(), "{other}");
        }
    }

    #[test]
    fn web_folders() {
        let root = url("https://a.test/pub/My%20set/");
        let html = r#"<title>Index of /pub</title><a href="?C=N;O=D">N</a><a href="/pub/">Up</a><a HREF='a%20b.zip'>a</a>
            <a href="a%20b.zip">again</a><a href=sub/>s</a><a href="https://evil.test/pub/My%20set/x">x</a><a href="../../etc">e</a>"#;
        assert!(is_listing(html) && !is_listing("<title>Shop</title>"));
        let (files, folders) = inside(html, &root, &root);
        assert_eq!((files, folders), (vec![root.join("a%20b.zip").unwrap()], vec![root.join("sub/").unwrap()]));
        assert_eq!(place(&root.join("sub/c.txt").unwrap(), &root), "My set/sub");
        assert_eq!(place(&url("https://a.test/c.txt"), &url("https://a.test/")), "a.test");
        assert_eq!(safe_folder("a/../..\\C:/con//b"), "a/download/download/C_/_con/b");
    }
}
