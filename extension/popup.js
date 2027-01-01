import { connect, offer } from "./link.js";
import { DEFAULTS, files, host, isExtension, skipsSite } from "./rules.js";

const $ = (id) => document.getElementById(id);
const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
const prefs = await chrome.storage.local.get(DEFAULTS);
const web = /^https?:/.test(tab?.url ?? "");
const site = host(tab?.url ?? "");

function problem(e) {
  $("problem").textContent = e?.message ?? "";
  $("problem").hidden = !e;
}

async function status(start) {
  try {
    const { running } = await (await connect(start))("status");
    $("state").textContent = running ? `${running} downloading` : "Connected";
    $("openrow").hidden = true;
    problem();
  } catch (e) {
    $("state").textContent = "Not connected";
    const closed = e.message === "NetForge is closed.";
    $("openrow").hidden = !closed;
    if (!closed) problem(e);
  }
}

$("on").checked = prefs.on;
$("on").onchange = (e) => chrome.storage.local.set({ on: e.target.checked });
$("siterow").hidden = !web;
$("site").textContent = site;
$("siteon").checked = !skipsSite(tab?.url ?? "", prefs.skipSites);
$("siteon").onchange = async (e) => {
  const { skipSites } = await chrome.storage.local.get(DEFAULTS);
  // A rule for "example.com" also covers this site, so turning it on has to remove that one.
  const rest = skipSites.filter((s) => !skipsSite(tab.url, [s]));
  await chrome.storage.local.set({ skipSites: e.target.checked ? rest : [...rest, site] });
};
$("options").onclick = () => chrome.runtime.openOptionsPage();
$("open").onclick = (e) => { e.target.disabled = true; status(true).finally(() => (e.target.disabled = false)); };

const origins = { origins: ["http://*/*", "https://*/*"] };
// Firefox lets people refuse this.
$("accessrow").hidden = await chrome.permissions.contains(origins);
$("access").onclick = () => chrome.permissions.request(origins).then((ok) => ($("accessrow").hidden = ok));

const size = (n) => (n > 0 ? (n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : `${(n / 1e6).toFixed(1)} MB`) : "");

function line(kind, name, note, go) {
  const b = document.createElement("button");
  for (const [cls, text] of [["kind num dim", kind], ["cut", name], ["num dim", note]]) {
    const s = document.createElement("span");
    s.className = cls;
    s.textContent = text;
    if (text || cls === "cut") b.append(s);
  }
  b.title = name;
  b.onclick = async () => {
    const note = b.lastChild;
    const before = note.textContent;
    b.disabled = true;
    note.textContent = "Working";
    problem();
    try {
      note.textContent = (await go(b)) ?? before;
      status(false);
    } catch (e) {
      problem(e);
      note.textContent = before;
      b.disabled = false;
    }
  };
  return b;
}

/** Asks NetForge for the qualities, and lists them below the button. */
async function choose(button, what) {
  const call = await connect(true);
  const found = await call("inspect", what);
  if (found.kind === "file") {
    await call("downloads", { ...what, filename: null });
    return "Added";
  }
  const names = { best: "Best", audio: "Sound only, MP3" };
  button.after(...found.tracks.map((t) => {
    const b = line("", names[t.quality] ?? `${t.quality.height}p`, size(t.size) || "size unknown", async () => {
      await (await connect(true))("downloads", { ...what, quality: t.quality, title: what.title ?? found.title });
      return "Added";
    });
    b.classList.add("quality");
    return b;
  }));
}

function fileName(url) {
  const last = new URL(url).pathname.split("/").pop();
  try {
    return decodeURIComponent(last) || host(url);
  } catch {
    return last; // a lone % in it
  }
}
const media = web ? ((await chrome.storage.session.get(`tab${tab.id}`))[`tab${tab.id}`] ?? []) : [];
$("media").append(...media.map((m) => line(m.kind, fileName(m.url), ["HLS", "DASH"].includes(m.kind) ? host(m.url) : size(m.size) || host(m.url), async (b) => {
  const what = await offer(m.url, m.referer || tab.url);
  if (["HLS", "DASH"].includes(m.kind)) return choose(b, { ...what, title: tab.title, filename: tab.title });
  await (await connect(true))("downloads", what);
  return "Added";
})));

$("page").disabled = !web;
$("page").onclick = () => {
  const b = line("PAGE", tab.title || site, "", async (b) => choose(b, await offer(tab.url, null)));
  $("media").prepend(b);
  $("page").disabled = true;
  b.click();
};

/** Runs in the page. */
const readLinks = () => [...document.querySelectorAll("a[href], area[href]")].map((a) => ({ url: a.href, download: a.hasAttribute("download") }));

async function listFiles() {
  const [{ result }] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: readLinks });
  const list = files(result);
  if (!list.length) throw new Error("This page has no links to files.");
  const all = line("ALL", `Download all ${list.length} files`, "", async () => {
    const { count, error } = await chrome.runtime.sendMessage({ urls: list.map((f) => f.url), page: tab.url, folder: tab.title || site });
    if (error) throw new Error(error);
    return count === list.length ? "Added" : `${count} added`;
  });
  const name = (f) => (f.kind === "MAGN" ? new URL(f.url).searchParams.get("dn") || "Magnet link" : fileName(f.url));
  // shortcut: shows the first 200, as a longer list is no use in a popup; the button above takes all of them.
  $("media").prepend(...(list.length > 1 ? [all] : []), ...list.slice(0, 200).map((f) => line(f.kind, name(f), host(f.url), async () => {
    await (await connect(true))("downloads", await offer(f.url, tab.url));
    return "Added";
  })));
}

const whole = isExtension(tab?.url ?? "") ? "Download this extension" : /^(index of|directory listing for) /i.test(tab?.title ?? "") ? "Download this folder" : "";
if (whole) $("files").textContent = whole;
$("files").disabled = !web;
$("files").onclick = async () => {
  $("files").disabled = true;
  problem();
  try {
    if (!whole) return await listFiles();
    const { count } = await (await connect(true))("downloads", await offer(tab.url, null));
    $("files").textContent = count ? `Added ${count} files` : "Added";
  } catch (e) {
    problem(e);
    $("files").disabled = false;
  }
};

await status(false);
