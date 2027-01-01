import { DEFAULTS, list } from "./rules.js";

const $ = (id) => document.getElementById(id);

async function show() {
  const p = await chrome.storage.local.get(DEFAULTS);
  $("minMB").value = p.minMB;
  $("skipTypes").value = p.skipTypes.join(", ");
  $("skipSites").value = p.skipSites.join(", ");
}

$("form").onsubmit = async (e) => {
  e.preventDefault();
  await chrome.storage.local.set({ minMB: Number($("minMB").value), skipTypes: list($("skipTypes").value), skipSites: list($("skipSites").value) });
  await show();
  $("saved").textContent = "Rules saved.";
};
$("form").oninput = () => ($("saved").textContent = "");
await show();
