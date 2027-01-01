import { connect, offer } from "./link.js";
import { DEFAULTS, mediaKind, sizeOf, skipsSite, typeOf, wants } from "./rules.js";

// An update of NetForge replaces these files, but the browser goes on with those it has loaded.
fetch(chrome.runtime.getURL("manifest.json"))
  .then((r) => r.json())
  .then((m) => void (m.version !== chrome.runtime.getManifest().version && chrome.runtime.reload()))
  .catch(() => {}); // in the middle of an update

const prefs = () => chrome.storage.local.get(DEFAULTS);

// ---- Downloads

/** Links that the browser last asked for with a form. NetForge can't repeat those. */
const posted = new Set();
chrome.webRequest.onBeforeRequest.addListener(
  (r) => void (r.method === "GET" ? posted.delete(r.url) : posted.add(r.url)),
  { urls: ["http://*/*", "https://*/*"], types: ["main_frame", "sub_frame"] },
);

async function take(item) {
  const url = item.finalUrl || item.url;
  const size = item.totalBytes > 0 ? item.totalBytes : -1;
  const name = item.filename.split(/[\\/]/).pop();
  if (item.incognito || item.byExtensionId || posted.has(url)) return;
  if (!wants({ url, page: item.referrer ?? "", name, size }, await prefs())) return;
  try {
    await chrome.downloads.pause(item.id);
  } catch {
    // It finished already. That is fine for a small file, but a torrent file is only the start.
    if (typeOf(name) !== "torrent") return;
  }
  try {
    const call = await connect(true);
    await call("downloads", await offer(url, item.referrer, { filename: name, size: size < 0 ? null : size, takeover: true }));
  } catch (e) {
    console.warn("NetForge left this one to the browser:", e.message);
    await chrome.downloads.resume(item.id).catch(() => {});
    return;
  }
  await chrome.downloads.cancel(item.id);
  await chrome.downloads.removeFile(item.id).catch(() => {}); // there only if it had finished
  await chrome.downloads.erase({ id: item.id });
  await flash("✓");
}

if (chrome.downloads.onDeterminingFilename) {
  // Only now does Chromium know the real name.
  chrome.downloads.onDeterminingFilename.addListener((item, suggest) => {
    suggest();
    take(item);
  });
} else {
  // Firefox also reports old downloads here when it starts.
  chrome.downloads.onCreated.addListener((item) => item.state === "in_progress" && take(item));
}

// ---- Magnet links that were clicked, and lists of files from the popup

/** Sends each link, and returns how many NetForge took. */
async function takeAll(urls, page, folder) {
  const call = await connect(true);
  let n = 0;
  for (const url of urls) {
    try {
      await call("downloads", await offer(url, page, { folder }));
      n++;
    } catch (e) {
      console.warn("NetForge didn't take", url, e.message);
    }
  }
  return n;
}

async function takeMagnet(url, page) {
  const { on, skipSites } = await prefs();
  if (!on || skipsSite(page, skipSites)) return false;
  await (await connect(true))("downloads", await offer(url, null));
  await flash("✓");
  return true;
}

chrome.runtime.onMessage.addListener((message, sender, answer) => {
  if (message.magnet) {
    // Pages can't send this, but a broken one shouldn't get anything else through.
    if (!/^magnet:/i.test(message.magnet)) return;
    takeMagnet(message.magnet, sender.url ?? "").then(answer, () => answer(false));
  } else if (message.urls && sender.url?.startsWith(chrome.runtime.getURL(""))) {
    takeAll(message.urls, message.page, message.folder).then((count) => answer({ count }), (e) => answer({ error: e.message }));
  } else return;
  return true; // the answer comes later
});

async function flash(text) {
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  if (!tab) return;
  await chrome.action.setBadgeText({ tabId: tab.id, text }).catch(() => {});
  setTimeout(() => badge(tab.id), 2500);
}

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: "link", title: "Download with NetForge", contexts: ["link", "image", "video", "audio"] }, () => void chrome.runtime.lastError);
  chrome.action.setBadgeBackgroundColor({ color: "#3a3f48" });
});

chrome.contextMenus.onClicked.addListener(async (info) => {
  try {
    const call = await connect(true);
    await call("downloads", await offer(info.linkUrl || info.srcUrl, info.pageUrl));
    await flash("✓");
  } catch (e) {
    console.warn("NetForge:", e.message);
    await flash("!");
  }
});

// ---- Videos on the page

// The browser ends this script when it is idle, so the lists live in its session storage.
const key = (tab) => `tab${tab}`;
const found = async (tab) => (await chrome.storage.session.get(key(tab)))[key(tab)] ?? [];
let queue = Promise.resolve();
/** One change at a time, or two videos at once would overwrite each other. */
const change = (work) => (queue = queue.then(work).catch((e) => console.warn("NetForge:", e.message)));

async function badge(tab) {
  const n = (await found(tab)).length;
  await chrome.action.setBadgeText({ tabId: tab, text: n ? String(n) : "" }).catch(() => {}); // the tab may be gone
}

/** The Referer of requests that are still under way. */
const referers = new Map();
const types = ["media", "xmlhttprequest", "object", "other"];
const filter = { urls: ["http://*/*", "https://*/*"], types };
const extra = chrome.webRequest.OnSendHeadersOptions?.EXTRA_HEADERS;
chrome.webRequest.onSendHeaders.addListener(
  (r) => {
    const referer = r.requestHeaders.find((h) => h.name.toLowerCase() === "referer")?.value;
    if (r.tabId >= 0 && referer) referers.set(r.requestId, referer);
  },
  filter,
  extra ? ["requestHeaders", extra] : ["requestHeaders"],
);
const forget = (r) => referers.delete(r.requestId);
chrome.webRequest.onErrorOccurred.addListener(forget, filter);
chrome.webRequest.onResponseStarted.addListener(
  (r) => {
    const referer = referers.get(r.requestId);
    forget(r);
    if (r.tabId < 0 || r.incognito || r.statusCode >= 400) return;
    const type = r.responseHeaders.find((h) => h.name.toLowerCase() === "content-type")?.value ?? "";
    const size = sizeOf(r.responseHeaders);
    const kind = mediaKind(r.url, type, size);
    if (!kind) return;
    change(async () => {
      const list = await found(r.tabId);
      if (list.length >= 30 || list.some((m) => m.url === r.url)) return;
      await chrome.storage.session.set({ [key(r.tabId)]: [...list, { url: r.url, kind, size, referer: referer ?? null }] });
      await badge(r.tabId);
    });
  },
  filter,
  ["responseHeaders"],
);

const clear = (tab) => change(async () => {
  await chrome.storage.session.remove(key(tab));
  await badge(tab);
});
chrome.webRequest.onBeforeRequest.addListener((r) => void (r.tabId >= 0 && clear(r.tabId)), { urls: ["http://*/*", "https://*/*"], types: ["main_frame"] });
chrome.tabs.onRemoved.addListener(clear);
