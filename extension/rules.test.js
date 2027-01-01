import assert from "node:assert/strict";
import test from "node:test";
import { DEFAULTS, list, mediaKind, sizeOf, skipsSite, wants } from "./rules.js";

test("takes over what the rules allow", () => {
  const item = { url: "https://cdn.a.com/x.zip", page: "https://a.com/", name: "C:\\d\\x.zip", size: 5e6 };
  const prefs = { ...DEFAULTS, skipTypes: ["pdf"], skipSites: ["bank.com"] };
  assert.ok(wants(item, prefs));
  assert.ok(wants({ ...item, size: -1 }, prefs));
  for (const change of [{ size: 999_999 }, { name: "x.PDF" }, { url: "blob:https://a.com/1" }, { page: "https://my.bank.com/" }, { url: "https://bank.com/x" }]) {
    assert.ok(!wants({ ...item, ...change }, prefs), JSON.stringify(change));
  }
  assert.ok(!wants(item, { ...prefs, on: false }));
  assert.ok(!skipsSite("https://notbank.com/", ["bank.com"]));
});

test("reads lists the way people type them", () => {
  assert.deepEqual(list(" .PDF, *.iso\nhttps://Bank.com/login bank.com"), ["pdf", "iso", "bank.com"]);
});

test("finds videos and not their parts", () => {
  const kind = (url, type = "", size = 9e6) => mediaKind(`https://a.com/${url}`, type, size);
  assert.equal(kind("v/master.m3u8?t=1", "text/plain", 200), "HLS");
  assert.equal(kind("play", "application/vnd.apple.mpegURL", 200), "HLS");
  assert.equal(kind("x.mpd"), "DASH");
  assert.equal(kind("film.mp4", "video/mp4"), "MP4");
  assert.equal(kind("get?id=1", "video/webm; codecs=vp9"), "WEBM");
  for (const [u, t, s] of [["1.ts", "video/mp2t"], ["1.m4s", "video/mp4"], ["beep.mp3", "audio/mpeg", 3000], ["a.js", "text/javascript"], ["x.mp4", "text/html"]]) assert.equal(kind(u, t, s), null, u);
});

test("reads sizes", () => {
  assert.equal(sizeOf([{ name: "Content-Range", value: "bytes 0-9/500" }, { name: "Content-Length", value: "10" }]), 500);
  assert.equal(sizeOf([{ name: "content-length", value: "10" }]), 10);
  assert.equal(sizeOf([]), -1);
});
