# NetForge

A download manager for Windows that uses all your internet connections at once, and lets you choose which connection each
program uses. Written in Rust with a native window: no web view, no Electron.

![Downloads over two connections](docs/downloads.png)

## What it does

- **Downloads** files in parts over Ethernet, Wi-Fi and a phone at the same time. Pause, resume after a restart, speed
  caps, data budgets, SHA-256 and MD5 checks.
- **Torrents, magnet links, FTP and web folders**, with their subfolders. Paste the link, or drop a torrent file on the window.
- **Browser extensions** as CRX or XPI files, from their page in the Chrome, Edge or Firefox store.
- **Videos** from pages that yt-dlp supports, with a choice of quality.
- **App Routing** gives each program its own connection, with failover or a kill-switch. It uses Windows' own connection
  policies: no driver, and nothing is injected into programs or games.
- **Quality of Service** marks the packets of games and calls, and slows NetForge's downloads down when the ping rises.
- **Archiver** opens ZIP, 7z, RAR, TAR, GZ, BZ2, XZ and ZST, also locked and split ones, and makes ZIP, 7z and TAR.
  **Save space** frees the archive bit by bit while it unpacks, so the disk never has to hold both.
- **Browser extension** for Edge, Chrome, Brave and Firefox that hands downloads to NetForge.
- **Automatic updates** from this page's releases, checked with SHA-256 and installed when NetForge closes. Settings turns them off.

![App Routing](docs/routing.png)

## Browser extension

1. In NetForge, open **Extension Bridge** and click **Connect browsers**.
2. Click **Show folder** there, then add the extension:
   - Edge, Chrome, Brave: open `edge://extensions`, `chrome://extensions` or `brave://extensions`, turn on **Developer mode**,
     choose **Load unpacked** and pick that `extension` folder.
   - Firefox: open `about:debugging`, choose **This Firefox**, then **Load Temporary Add-on**, and pick `manifest.json`. Firefox
     forgets it when it closes.
3. Download as usual. Files go to NetForge, and it starts if it is closed. So do magnet links you click.

Right-click a link, picture or video and choose **Download with NetForge** to send just that one. Click the NetForge icon for more:

- **Files on this page** lists every file, torrent and magnet link, one by one or all at once into a folder of their own. On a
  server's own folder list it says **Download this folder**, and in an extension store **Download this extension**.
- **Video** asks for the qualities. What the page has loaded already is listed above it.
- The switches turn it off everywhere or for one site. **Rules** sets the smallest size, file types and sites that stay in the
  browser.

The extension reloads itself after an update of NetForge. Coming from 0.3.0 or older, click the reload arrow of NetForge Bridge
on the browser's extensions page once.

Torrents use one connection, the fastest, and share what they have while they load, with at most 1 MB/s. Only download what you
have the right to.

## Requirements

Windows 11, 64-bit. App Routing needs administrator rights once, to install its service. Everything else runs without.

## Build

You need [Rust](https://rustup.rs) with the MSVC build tools. In PowerShell 7:

```powershell
.\scripts\fetch-tools.ps1                       # downloads yt-dlp, ffmpeg, 7-Zip and aria2 into tools\
cargo run --release -p netforge-desktop         # starts the app
```

To run all checks, which also need [Node.js](https://nodejs.org) for the extension's test:

```powershell
.\scripts\check.ps1
```

`.\scripts\check.ps1 -Installer` also makes a setup, and needs [NSIS](https://nsis.sourceforge.io). The setup isn't signed, so
Windows may warn about it.

[ARCHITECTURE.md](ARCHITECTURE.md) explains how it works inside.

## Known limits

- Windows looks up names (DNS) for all programs itself, so those lookups don't follow a program's rule.
- Most internet providers remove packet marks, so those mainly help inside your own network.
- A download can only use several connections if the server supports ranges.

- **Save space** works for ZIP, 7z with several blocks and RAR 5 that isn't solid, on NTFS disks. Other archives need the full
  room, and go to the Recycle Bin afterwards. 7-Zip's default settings make one solid block for anything up to a few GB.

## License

[MIT](LICENSE). Other parts keep their own licenses:

- Fonts in `apps/desktop/native/assets`: Inter and JetBrains Mono, SIL Open Font License 1.1.
- The tools that `fetch-tools.ps1` downloads aren't part of this repository. NetForge runs them as separate programs:
  [yt-dlp](https://github.com/yt-dlp/yt-dlp) (Unlicense), [ffmpeg](https://github.com/yt-dlp/FFmpeg-Builds) (GPL), [aria2](https://aria2.github.io) (GPL 2) and
  [7-Zip](https://www.7-zip.org) (LGPL, with the unRAR restriction). Anyone who passes on a setup that contains them has to follow
  those licenses too.

Only download what you have the right to.
