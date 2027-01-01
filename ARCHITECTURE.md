# NetForge architecture

Windows 11 x64 first. Everything that touches the OS sits behind a trait, so Linux needs new
implementations and no changes to the engine.

## Directory tree

```
netforge-rs/
  Cargo.toml                 workspace, shared dependency versions
  ARCHITECTURE.md
  scripts/
    check.ps1                build and test everything, and make the installer
    fetch-tools.ps1          yt-dlp, ffmpeg, 7-Zip. Pinned, SHA-256 checked
  crates/
    multi-nic/               adapter discovery, telemetry, bound sockets
      src/lib.rs             AdapterSource trait, Adapter, Meter, pinned connect
      src/health.rs          jitter, loss, and the best connection for games
      src/windows.rs         GetAdaptersAddresses, GetIfEntry2, IP_UNICAST_IF
    dl-engine/
      src/lib.rs             Engine: add, pause, resume, remove, list
      src/plan.rs            chunk planning, work stealing, hedging (pure, no I/O)
      src/http.rs            TLS, redirects, probe and range requests
      src/store.rs           SQLite state
      src/prefs.rs           adapter and app choices, data budgets
      src/limit.rs           speed caps that several connections share
      src/pace.rs            slows downloads while a game or call runs, by the ping
      src/media.rs           yt-dlp and ffmpeg: qualities, progress, joined file
      src/proxy.rs           loopback proxy that keeps yt-dlp on one adapter
      src/name.rs            Content-Disposition and safe file names
    ipc/
      src/server.rs          the app's authenticated server on 127.0.0.1
      src/host.rs            netforge-host.exe: native messaging, also `install` and `uninstall`
      src/install.rs         registry entries and manifests for the browsers
    net-router/
      src/rules.rs           what a rule means, and which programs can't have one
      src/metric.rs          the default connection, as interface metrics that are put back
      src/marks.rs           packet marks, as temporary Windows QoS policies
      src/probe.rs           what routers do with marked packets
      src/traffic.rs         bytes of each program, from Windows' event tracing
      src/wfp.rs             routes and kill-switch in the Windows Filtering Platform
      src/core.rs            keeps Windows in step with rules and adapters
      src/link.rs            the named pipe between app and service
      src/setup.rs           installs and removes the service
      src/programs.rs        running programs, icons, anti-cheat systems
      src/main.rs            netforge-router.exe, the service
    archiver/
      src/lib.rs             list, test, extract and create; safe unpacking
      src/seven.rs           runs 7-Zip: passwords, progress, errors
      src/name.rs            which files are archives, and the parts of split ones
  apps/
    desktop/
      native/                the window, drawn with egui; no web view
        src/main.rs          starts the engines, and sends their news to the window
        src/gui.rs           frame, sidebar, quick add, command palette
        src/kit.rs           colours, text, buttons, fields, right-click menus
        src/charts.rs        sparklines, chunk map, stacked speeds
        src/downloads.rs, networks.rs, routing_page.rs, archiver_page.rs, pages.rs
        src/archives.rs      archive tasks in the background, and Auto-Extract
        src/update.rs        looks for a newer release, and runs its setup after NetForge has closed
        src/tests.rs         draws every page without a window and right-clicks in it
        installer.nsi        the setup
  extension/                 Manifest V3, one folder for Chromium and Firefox
```

## Key traits

```rust
/// multi-nic: the only OS-specific part of adapter handling.
pub trait AdapterSource: Send + Sync + 'static {
    fn list(&self) -> io::Result<Vec<Adapter>>;
    /// Makes the socket use this adapter for its route, not only its address.
    fn pin(&self, socket: &socket2::Socket, adapter: &Adapter, v6: bool) -> io::Result<()>;
    fn ping(&self, adapter: &Adapter, to: Ipv4Addr, timeout: Duration) -> Option<Duration>;
}

/// net-router: makes Windows do exactly this and nothing else. Nothing wanted removes everything.
pub trait Enforcer: Send {
    fn apply(&mut self, wanted: &Wanted) -> Outcome;
    fn problem(&self) -> Option<String>;
}
```

`archiver` has no trait, as 7-Zip itself runs on every system. Its entry point is the struct `Archiver` with
`list`, `test`, `extract` and `create`.

## How a striped download works

1. **Probe.** `GET` with `Range: bytes=0-0`, because many servers answer `HEAD` wrongly. `206` with a
   `Content-Range` total means ranges work. `200` means a single stream on the fastest allowed adapter.
2. **Plan.** Chunks of 2 to 8 MB by file size. Progress is kept per chunk as bytes written.
3. **Run.** Each adapter has its own connections. Every socket is bound to the adapter's address
   *and* pinned to its interface index. Binding alone leaves the route to Windows.
4. **Weight.** Workers pull chunks when idle, so a faster adapter takes more. The moving average of
   each adapter's speed decides who may steal, and how a range is split.
5. **Hedge.** With no free chunk left, an idle worker splits the slowest remaining range, or repeats
   its tail when it is too small to split. The first copy to finish wins and the other is cancelled.
6. **Fail over.** A failed connection returns its unwritten range to the pool. An adapter that keeps
   failing rests, with exponential backoff.
7. **Verify.** Requests carry `If-Range` with the ETag or Last-Modified. A changed file restarts
   cleanly and never mixes two versions.
8. **Finish.** Flush, check the length, then rename `.part` to the real name.

Bytes are flushed to the file before SQLite records them. A crash can repeat work but not skip it.

## Queue, caps and budgets

- A few downloads run at once (3 by default). The others wait as `queued`, oldest first.
- Each received block passes three caps: its download's, its adapter's, and Slow Mode's.
- A budget counts what NetForge loads, not what other programs use. With `stop`, a spent adapter is
  left out like one that is turned off.
- A checksum (SHA-256 or MD5) is compared before the file gets its real name.

## Video and audio pages

`inspect` probes the link first. A page, HLS or DASH link goes to yt-dlp, which lists the qualities.
The download then uses **one** adapter at a time, because many sites tie their links to the address
that asked. yt-dlp and ffmpeg reach the internet only through a loopback proxy with a random login
per run, and that proxy connects through the pinned adapter. They run in a job object, so they end
with the download. If one adapter fails, the next one continues.

## Torrents, magnet links, FTP and web folders

These go to aria2, one process per download, which is asked and steered over JSON-RPC on loopback with a random key. It is tied
to **one** adapter's address, because it doesn't say which address got the bytes, and budgets need that. Links and the key reach
it in files and not in its arguments. A web link that turns out to be a torrent file becomes the torrent: the file moves to
`.netforge-<id>.part\source.torrent`, and as long as it is there, the download is one of a torrent.

Web folders are the lists that servers such as Apache, nginx and Python make. `folder` reads them, never leaves the folder it was
given, and adds each file as a download of its own. Store pages are turned into the address of the package.

## SQLite schema

```sql
CREATE TABLE download (
  id INTEGER PRIMARY KEY, url TEXT NOT NULL, headers TEXT NOT NULL, state TEXT NOT NULL, error TEXT,
  path TEXT, size INTEGER, ranges INTEGER, etag TEXT, modified TEXT,
  options TEXT NOT NULL DEFAULT '{}' -- JSON: quality, title, name, folder, checksum, cap; added to older files
);
-- Chunks can be split while they run, so each one is known by its first byte.
CREATE TABLE chunk (
  download_id INTEGER NOT NULL REFERENCES download(id) ON DELETE CASCADE,
  start INTEGER NOT NULL, len INTEGER NOT NULL, done INTEGER NOT NULL, adapter TEXT,
  PRIMARY KEY (download_id, start)
) WITHOUT ROWID;
-- JSON under "app" and "adapter:<id>".
CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE usage (adapter TEXT NOT NULL, day TEXT NOT NULL, bytes INTEGER NOT NULL, PRIMARY KEY (adapter, day)) WITHOUT ROWID;
```

## IPC contract

### Window to engines

The window and the engines are one program, so there is no protocol between them.

- The window calls an engine through `Gui::later` or `Gui::attempt`. The work runs on the async runtime, and the answer
  comes back to the window as a closure.
- The engines send news with `Post::tell`, which also asks for a redraw: telemetry once a second, downloads and
  archives at most four times a second and only when something changed, routing after a change.
- Without news, input or motion the window draws nothing.
- With `NETFORGE_TEST` set (or in a debug build) the app uses its own data folder and leaves the browsers alone, so that it
  can run beside the installed one.

### Browser extension to app

1. The extension sends `{ start }` to the native host `app.netforge.host`.
2. The host reads `bridge.json` in the app's folder, and asks that port for
   `GET /v1/hello?<nonce>`. Only NetForge can answer with `sha256(nonce, token)`, so the token never
   goes to a program that took over an old port. With `start`, the host opens NetForge if needed.
3. The host returns `{ port, token }` or `{ error }`. The extension stores neither.
4. The rest is `http://127.0.0.1:<port>/v1/...` with `Authorization: Bearer <token>`.

| Call | Body | Returns |
|---|---|---|
| `GET status` | none | `{ version, running }` |
| `POST inspect` | `Offer` | `Found`, as for the window |
| `POST downloads` | `Offer` | `{ id }` |

`Offer` is `{ url, filename?, size?, referer?, userAgent?, cookies?, quality?, title?, takeover? }`.
Errors come as `{ error }`.

- The token is 256 random bits per install. Only this Windows user, administrators and the system can read it.
- The server listens on 127.0.0.1 only, checks `Host` and `Origin`, and sends no CORS headers.
- With `takeover`, NetForge first checks that the link gives it the same file. If not, the browser
  goes on with its own download, which was only paused.
- Cookies go only to the host they belong to. yt-dlp gets them in a temporary file, which is deleted
  after it ends. The list forgets them when a download finishes.

### App to netforge-router

JSON lines over `\\.\pipe\netforge-router`. Only Windows, administrators and the installing user may open it,
and nobody from the network.

```
{ "op": "status" }
{ "op": "set", "config": { ... } }        the whole configuration, `Config` in api.ts
{ "op": "traffic" }                       bytes of each process and local address
{ "op": "probe", "adapter": "<id>" }
{ "op": "bye" }                           NetForge closes
```

All return `{ version, config, active, rules, problems, error, traffic, probe }`. A rule's `state` is `active`,
`waiting` (adapter offline, another one is used), `blocked` (adapter offline, strict), `failed` or `off`.

- The service runs as the system from `Program Files\NetForge`, where only administrators can write.
  It keeps `rules.json` there, with the adapters' GUIDs, which stay the same after a restart or another cable.
- **Rules.** A rule names a program or a folder. It leads to an adapter, to the role `default` or `priority`,
  or follows its group. With `children`, programs that a launcher starts get the same rule, and are remembered.
- **Route.** A Windows connection policy (`FwpmConnectionPolicyAdd0`, Windows 11) for the program's path, for TCP
  and UDP, IPv4 and IPv6. Windows ignores those unless "route policies" are on for the whole PC. The service turns
  them on while it runs, only until the next restart of Windows, and off again when it stops.
- **Strict** is a set of block filters for every other adapter, or for all of them when the adapter is offline.
  They are replaced in one transaction. If the service crashes they stay, and Windows starts it again.
- **Default connection.** The chosen adapter gets a lower interface metric. The old values go to `metrics.json`
  first and are put back when the role goes, the service stops, or after a crash at its next start. VPNs keep their place.
- **Off means off.** Turning routing off, closing NetForge (`bye`), or ten seconds without a sign of it after a
  crash all remove policies, filters, marks and metrics. Only with `background` do the rules outlive the window.
- This PC itself (localhost) is always reachable. Programs in the Windows folder, Defender and NetForge
  can't have rules.
- **Game Protection.** Every 2 seconds the app looks which programs with `game` run, and takes their adapters
  out of the download pool. If no adapter is left, downloads wait and don't fail.
- Nothing is injected, no driver is added, and games are only asked for their path.

## Outside dependencies

| What | Why | Note |
|---|---|---|
| MSVC build tools, Windows SDK | Rust on Windows | part of Visual Studio |
| egui, eframe (OpenGL) | the window | replaces Tauri, WebView2 and React |
| yt-dlp, ffmpeg | video pages, HLS, DASH, muxing | run as separate programs |
| aria2 | torrents, magnet links, FTP | runs as a separate program |
| NSIS | the installer | `scripts/check.ps1 -Installer` finds it |
| 7-Zip | 7z, RAR, split archives | full 7z.dll is needed for RAR |

### Why connection policies for routing

| Way | Verdict |
|---|---|
| Connection policies and block filters (chosen) | Part of Windows 11. Windows picks the adapter itself when a connection starts, so TCP, UDP and IPv6 work alike and nothing slows packets down. No driver, nothing injected. |
| WFP callout that redirects `connect` | Needs a kernel driver of our own that Microsoft has signed. Anti-cheat systems look closely at those. |
| Wintun, a virtual adapter | Every packet takes a detour through NetForge, which would also need its own TCP and UDP forwarding. Games see a VPN. |

### Quality of Service

- Tiers set the DSCP field: Voice 46 (EF), Gaming 32 (CS4), Normal 0, Bulk 8 (CS1). Programs on the priority
  connection default to Gaming, and NetForge's downloads to Bulk.
- **Marks** are Windows' own policy-based QoS. The service adds policies to the *active* store, by program path.
  That works on Windows 11 Home without gpedit, and they vanish with a restart even if nothing cleans up. Windows
  itself keeps the two ECN bits beside the mark and fixes the checksums.
- **Local queue.** Download data waits at the provider, not in this PC, so sending marked packets first can't help
  there. While a program of the upper tiers runs, NetForge asks for less data as soon as the ping rises (`pace.rs`).
- **Probe.** ICMP with and without a mark to 1.1.1.1 with a growing hop limit. Routers quote the packet they
  received, which shows where the mark was lost. "WAN: Unknown" means that no router beyond the first quoted it.

### Archives

- Everything is unpacked into a hidden folder beside its destination, and moved out when it is complete. Existing
  files are never replaced. Paths that lead out of the folder stop the whole archive, and links are left out.
- Passwords go to 7-Zip through its input, never through the command line. They are kept in memory only, until
  the task is done.
- Auto-Extract starts when a download finishes, and for a split archive when its last part does. With "delete
  afterwards", the archive goes to the Recycle Bin, but only if 7-Zip found no fault at all.

- **Saving space** (`space.rs`, as HatchZip does). Files are unpacked in groups of about 256 MB. Once a group is complete,
  checked and written to the disk itself, its data in the archive becomes a hole, which NTFS frees at once. The index
  stays, so 7-Zip can open the rest at any time. A journal in the archive's `netforge` stream says how far this came, so
  after a stop or a power failure, extracting again goes on. It works for ZIP, 7z with several blocks and RAR 5 that isn't
  solid, also split and locked. All others, and those on FAT or exFAT, need the full room and then go to the Recycle Bin.

### Installer

For one Windows user, without administrator rights, into `%LOCALAPPDATA%\Programs\NetForge`. Only App Routing asks
for them, when it is turned on. Uninstalling takes NetForge out of the browsers and offers to remove the service.

## Proving the routing and the marks

```
cargo test -p net-router --test service -- --ignored --nocapture      each program's TCP and UDP leave over its adapter; everything is gone when it is off
cargo test -p net-router --test windows -- --ignored --nocapture      as administrator: marks on real packets, none left afterwards
cargo test -p dl-engine --test saturation -- --ignored --nocapture    ping while downloads fill the line, without and with pacing
```

By hand, with Wireshark: capture on the priority adapter with the display filter `ip.dsfield.dscp == 32` (Gaming),
`== 46` (Voice) or `== 8` (Bulk). Start a pinned program, and its packets show up. Turn Quality of Service
off, and new packets of it show `ip.dsfield.dscp == 0`. Capture on the other adapter with `ip.addr ==` a server of the
program: nothing should appear. With Npcap, Wireshark sees packets after Windows has marked them.

## Known limits

- Rules hold for new connections. A program's launcher, updater or anti-cheat service is a program of its own.
- An update that changes a program's path, as with Discord, needs a new rule.
- Windows looks up names for all programs in one service, so those lookups don't follow a rule, not even a strict one.
- While the service is off or starting, strict rules don't hold.
- Marks and routes need the program's real path. Store apps in `WindowsApps` get a new one with every update.
- NetForge can only slow its own downloads, not those of a browser or Steam.
- ZIP passwords are limited to English letters, digits and signs, as 7-Zip refuses others.
- Two adapters behind the same router share one internet line, so bonding them adds little.
- Until a download finishes, its cookies and other headers are stored unencrypted in the SQLite file of this Windows user.
- Names are resolved by Windows, so DNS lookups are not tied to an adapter.
- Downloads from servers that refuse ranges, or limit each visitor, don't get faster.
