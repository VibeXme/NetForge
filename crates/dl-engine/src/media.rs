//! Video and audio pages, through yt-dlp and ffmpeg as separate programs.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::http::Target;
use crate::{Error, Result};

/// What to take from a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Best,
    /// The best picture that is at most this many pixels high.
    Height(u32),
    /// Sound only, as MP3.
    Audio,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Track {
    pub quality: Quality,
    /// An estimate; the site often doesn't say.
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Page {
    pub title: String,
    pub tracks: Vec<Track>,
}

fn media(e: impl std::fmt::Display) -> Error {
    Error::Media(e.to_string())
}

/// The browser's cookies as yt-dlp wants them. Not in the arguments, which other programs can see.
struct Cookies(PathBuf);

impl Cookies {
    fn write(url: &str, header: &str) -> Result<Self> {
        use std::io::Write;
        let url = url::Url::parse(url).map_err(media)?;
        let (host, secure) = (url.host_str().unwrap_or_default(), if url.scheme() == "https" { "TRUE" } else { "FALSE" });
        let mut name = [0; 16];
        getrandom::fill(&mut name).map_err(media)?;
        let path = std::env::temp_dir().join(format!("netforge-{:032x}.txt", u128::from_le_bytes(name)));
        let mut file = std::fs::File::create_new(&path).map_err(media)?;
        let file_guard = Cookies(path);
        let mut text = String::from("# Netscape HTTP Cookie File\n");
        for (k, v) in header.split(';').filter_map(|c| c.trim().split_once('=')) {
            text += &format!("{host}\tFALSE\t/\t{secure}\t0\t{k}\t{v}\n");
        }
        file.write_all(text.as_bytes()).map_err(media)?;
        Ok(file_guard)
    }
}

impl Drop for Cookies {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn command(tools: &Path, proxy: &str, target: &Target) -> Result<(Command, Option<Cookies>)> {
    let exe = tools.join("yt-dlp.exe");
    if !exe.exists() || !tools.join("ffmpeg.exe").exists() {
        return Err(media("yt-dlp or ffmpeg is missing. Run scripts\\fetch-tools.ps1"));
    }
    let mut c = Command::new(exe);
    c.args(["--ignore-config", "--color", "never", "--encoding", "utf-8", "--no-playlist", "--js-runtimes", "node", "--ffmpeg-location"]).arg(tools);
    // In the environment rather than the arguments, which other users of this PC can see.
    for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
        c.env(name, proxy);
    }
    c.env_remove("NO_PROXY").env_remove("ALL_PROXY");
    let mut cookies = None;
    for (name, value) in &target.headers {
        if name.eq_ignore_ascii_case("cookie") {
            let file = Cookies::write(target.original.as_str(), value)?;
            c.arg("--cookies").arg(&file.0);
            cookies = Some(file);
        } else {
            c.arg("--add-headers").arg(format!("{name}:{value}"));
        }
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok((c, cookies))
}

/// yt-dlp's last complaint, without its decoration.
fn complaint(stderr: &str) -> Error {
    let line = stderr.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR: ")).unwrap_or("yt-dlp stopped without saying why");
    let line = line.split("; please report this issue").next().unwrap_or(line);
    media(line.chars().take(300).collect::<String>())
}

pub async fn inspect(tools: &Path, proxy: &str, target: &Target) -> Result<Page> {
    let (mut c, _cookies) = command(tools, proxy, target)?;
    let mut child = c.args(["--dump-single-json", "--", target.original.as_str()]).spawn().map_err(media)?;
    let _group = Group::around(&child)?;
    let (mut out, mut err) = (vec![], vec![]);
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    tokio::try_join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err)).map_err(media)?;
    if !child.wait().await.map_err(media)?.success() {
        return Err(complaint(&String::from_utf8_lossy(&err)));
    }
    parse(&serde_json::from_slice(&out).map_err(media)?)
}

fn parse(page: &Value) -> Result<Page> {
    if page["_type"] == "playlist" {
        return Err(media("that link is a playlist. Open one of its videos and use that link"));
    }
    let none = vec![];
    let formats = page["formats"].as_array().unwrap_or(&none);
    let size = |f: &Value| f["filesize"].as_f64().or(f["filesize_approx"].as_f64()).map(|s| s as u64);
    let has = |f: &Value, what: &str| f[what].as_str().is_some_and(|c| c != "none");
    let sound = formats.iter().filter(|f| has(f, "acodec") && !has(f, "vcodec")).filter_map(size).max();
    let mut heights: Vec<u32> = formats.iter().filter(|f| has(f, "vcodec")).filter_map(|f| f["height"].as_u64()).map(|h| h as u32).collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();
    let mut tracks: Vec<Track> = heights
        .iter()
        .map(|&h| {
            let at = formats.iter().filter(|f| has(f, "vcodec") && f["height"].as_u64() == Some(h as u64));
            let size = at.filter_map(|f| Some(size(f)? + if has(f, "acodec") { 0 } else { sound.unwrap_or(0) })).max();
            Track { quality: Quality::Height(h), size }
        })
        .collect();
    if tracks.is_empty() {
        tracks.push(Track { quality: Quality::Best, size: size(page) });
    }
    // A missing field means that the site didn't say, so sound may well be there.
    if formats.is_empty() || formats.iter().any(|f| f["acodec"] != "none") {
        tracks.push(Track { quality: Quality::Audio, size: sound });
    }
    Ok(Page { title: page["title"].as_str().unwrap_or("Video").into(), tracks })
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Progress of one stream. Picture and sound often come as two.
    Stream { file: String, done: u64, total: Option<u64> },
    Finished(PathBuf),
}

fn event(line: &str) -> Option<Event> {
    if let Some(path) = line.strip_prefix("NF-FILE|") {
        return Some(Event::Finished(path.into()));
    }
    let mut f = line.strip_prefix("NF|")?.splitn(4, '|');
    let mut number = || f.next().and_then(|n| n.parse::<f64>().ok()).map(|n| n as u64);
    let (done, total, estimate) = (number()?, number(), number());
    Some(Event::Stream { file: f.next()?.into(), done, total: total.or(estimate) })
}

/// Downloads into `dir`, where an earlier try may have left parts to go on from.
pub async fn fetch(tools: &Path, proxy: &str, target: &Target, quality: Quality, dir: &Path, mut on: impl FnMut(Event)) -> Result<()> {
    let (mut c, _cookies) = command(tools, proxy, target)?;
    c.args(["--newline", "--progress", "--no-simulate", "--continue", "--windows-filenames", "--no-mtime", "--concurrent-fragments", "4"]);
    c.args(["--progress-template", "download:NF|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.filename)s"]);
    c.args(["--print", "after_move:NF-FILE|%(filepath)s", "--output", "%(title).150B.%(ext)s", "--paths"]).arg(dir);
    match quality {
        Quality::Audio => {
            c.args(["--format", "ba/b", "--extract-audio", "--audio-format", "mp3", "--audio-quality", "0"]);
        }
        Quality::Best | Quality::Height(_) => {
            let most = if let Quality::Height(h) = quality { format!("[height<={h}]") } else { String::new() };
            // H.264 and AAC play everywhere, but never at the price of a smaller picture.
            c.args(["--format", &format!("bv*{most}+ba/b{most}/b"), "--format-sort", "res,vcodec:h264,acodec:aac", "--merge-output-format", "mp4/mkv"]);
        }
    }
    let mut child = c.args(["--", target.original.as_str()]).spawn().map_err(media)?;
    let _group = Group::around(&child)?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stderr = child.stderr.take().unwrap();
    let mut err = vec![];
    let read = async {
        while let Some(line) = lines.next_line().await? {
            if let Some(e) = event(line.trim_end()) {
                on(e);
            }
        }
        Ok(())
    };
    tokio::try_join!(read, async { stderr.read_to_end(&mut err).await.map(|_| ()) }).map_err(media)?;
    if child.wait().await.map_err(media)?.success() { Ok(()) } else { Err(complaint(&String::from_utf8_lossy(&err))) }
}

/// Ends yt-dlp together with everything it started. Killing only the first process would leave the rest running.
pub struct Group(#[cfg(windows)] #[allow(dead_code, reason = "closing it ends the programs")] std::os::windows::io::OwnedHandle);

impl Group {
    #[cfg(windows)]
    pub fn around(child: &Child) -> Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(media(std::io::Error::last_os_error()));
            }
            let job = OwnedHandle::from_raw_handle(job as _);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            let process = child.raw_handle().ok_or_else(|| media("the program ended at once"))?;
            if SetInformationJobObject(job.as_raw_handle() as _, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size) == 0
                || AssignProcessToJobObject(job.as_raw_handle() as _, process as _) == 0
            {
                return Err(media(std::io::Error::last_os_error()));
            }
            Ok(Group(job))
        }
    }

    #[cfg(not(windows))]
    pub fn around(_: &Child) -> Result<Self> {
        Ok(Group())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_each_height_once() {
        let page = parse(&json!({ "title": "T", "formats": [
            { "vcodec": "none", "acodec": "none", "height": 90 },
            { "vcodec": "none", "acodec": "opus", "filesize": 10 },
            { "vcodec": "vp9", "acodec": "none", "height": 1080, "filesize_approx": 100.5 },
            { "vcodec": "h264", "acodec": "none", "height": 1080, "filesize": 200 },
            { "vcodec": "h264", "acodec": "aac", "height": 360, "filesize": 50 },
        ]})).unwrap();
        let t = |quality, size| Track { quality, size };
        assert_eq!(page.tracks, [t(Quality::Height(1080), Some(210)), t(Quality::Height(360), Some(50)), t(Quality::Audio, Some(10))]);
        let bare = parse(&json!({ "title": "T" })).unwrap();
        assert_eq!(bare.tracks[0].quality, Quality::Best);
        assert!(parse(&json!({ "_type": "playlist" })).is_err());
    }

    #[test]
    fn reads_progress() {
        assert_eq!(event("NF|5|NA|20.7|a|b.mp4"), Some(Event::Stream { file: "a|b.mp4".into(), done: 5, total: Some(20) }));
        assert_eq!(event("NF-FILE|C:\\x\\日.mp4"), Some(Event::Finished("C:\\x\\日.mp4".into())));
        assert_eq!(event("[info] hello"), None);
        assert!(complaint("WARNING: x\nERROR: [a] b: gone; please report this issue on x").to_string().ends_with("[a] b: gone"));
    }
}
