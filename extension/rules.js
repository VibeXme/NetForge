// What to take over and what counts as a video. No browser APIs, so that Node can test it.

export const DEFAULTS = { on: true, minMB: 0, skipTypes: [], skipSites: [] };

export function host(url) {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

const last = (text) => text.split(/[\\/]/).pop();

export function typeOf(name) {
  return /\.([a-z0-9]{1,8})$/i.exec(last(name))?.[1].toLowerCase() ?? "";
}

/** "example.com" also covers "files.example.com". */
export const skipsSite = (url, sites) => sites.some((s) => host(url) === s || host(url).endsWith(`.${s}`));

/** Splits what the user typed: commas, spaces or lines, with or without "*.", "." or "https://". */
export const list = (text) =>
  [...new Set(text.toLowerCase().split(/[\s,;]+/).map((t) => t.replace(/^https?:\/\//, "").replace(/\/.*$/, "").replace(/^[*.]+/, "")).filter(Boolean))];

/** item: { url, page, name, size }, where a size of -1 means unknown. */
export function wants(item, prefs) {
  if (!prefs.on || !/^https?:/.test(item.url)) return false;
  if (skipsSite(item.url, prefs.skipSites) || skipsSite(item.page, prefs.skipSites)) return false;
  if (prefs.skipTypes.includes(typeOf(item.name))) return false;
  return item.size < 0 || typeOf(item.name) === "torrent" || item.size >= prefs.minMB * 1e6;
}

const PAGES = ["htm", "html", "xhtml", "shtml", "php", "asp", "aspx", "jsp", "jspx", "do", "cgi", "cfm"];

/** The files among a page's links, each once. links: { url, download }, where download says that the page calls it one. */
export function files(links) {
  const all = new Map();
  for (const { url, download } of links) {
    if (/^magnet:/i.test(url)) all.set(url, "MAGN");
    else if (/^(https?|ftp):/.test(url)) {
      const type = typeOf(new URL(url).pathname);
      if (download || (/[a-z]/.test(type) && !PAGES.includes(type))) all.set(url.split("#")[0], type.toUpperCase().slice(0, 4) || "FILE");
    }
  }
  return [...all].map(([url, kind]) => ({ url, kind }));
}

/** The page of one extension in the stores of Chrome, Edge or Firefox. */
export const isExtension = (url) =>
  /^https:\/\/(chromewebstore\.google\.com|chrome\.google\.com\/webstore|microsoftedge\.microsoft\.com\/addons)\/detail\/|^https:\/\/addons\.mozilla\.org\/.*\/addon\/[^/]/.test(url);

const STREAMS = { m3u8: "HLS", mpd: "DASH" };
const FILES = ["mp4", "webm", "mkv", "mov", "m4v", "flv", "avi", "mp3", "m4a", "ogg", "opus", "flac", "wav", "aac"];

/** The kind of a response worth listing, or null. Streams load many small parts, which aren't. */
export function mediaKind(url, type, size) {
  const ext = typeOf(new URL(url).pathname);
  type = type.toLowerCase();
  if (STREAMS[ext] || type.includes("mpegurl")) return STREAMS[ext] ?? "HLS";
  if (type.includes("dash+xml")) return "DASH";
  if (["ts", "m4s", "cmfv", "cmfa"].includes(ext) || type.includes("mp2t") || type.includes("iso.segment")) return null;
  const file = /^(video|audio)\//.test(type) || (FILES.includes(ext) && type.startsWith("application/octet-stream"));
  // shortcut: sounds and previews below 500 KB are left out, make it a setting when somebody misses one.
  if (!file || (size >= 0 && size < 500_000)) return null;
  return FILES.includes(ext) ? ext.toUpperCase() : type.split(/[/;]/)[1].toUpperCase().slice(0, 5);
}

/** The whole size from a range answer, else the length, else -1. */
export function sizeOf(headers) {
  const get = (name) => headers.find((h) => h.name.toLowerCase() === name)?.value;
  const size = /\/(\d+)$/.exec(get("content-range") ?? "")?.[1] ?? get("content-length");
  return size === undefined ? -1 : Number(size);
}
