// Magnet links go to NetForge. If that fails, the browser does with them what it always did.
addEventListener("click", async (e) => {
  const link = e.composedPath().find((n) => n instanceof HTMLAnchorElement && n.protocol === "magnet:");
  // Only real clicks: a page must not be able to start downloads on its own.
  if (!link || !e.isTrusted || e.button !== 0 || e.defaultPrevented) return;
  e.preventDefault();
  const taken = await chrome.runtime.sendMessage({ magnet: link.href }).catch(() => false);
  if (!taken) location.href = link.href;
});
