// The way to the app. Its native host tells where it listens and proves that it is NetForge.

const HOST = "app.netforge.host";

/** With `start`, NetForge is opened if it is closed. */
export async function connect(start) {
  let reply;
  try {
    reply = await chrome.runtime.sendNativeMessage(HOST, { start });
  } catch {
    throw new Error("This browser can't find NetForge. Open it, then choose Extension Bridge, Connect browsers.");
  }
  if (reply.error === "closed") throw new Error("NetForge is closed.");
  if (reply.error) throw new Error(reply.error);
  // Asked again each time and never stored, as the port changes and the token is a secret.
  return async (path, body) => {
    const r = await fetch(`http://127.0.0.1:${reply.port}/v1/${path}`, {
      method: body ? "POST" : "GET",
      headers: { Authorization: `Bearer ${reply.token}` },
      body: body && JSON.stringify(body),
    });
    const answer = await r.json();
    if (!r.ok) throw new Error(answer.error);
    return answer;
  };
}

/** Everything a server may ask for, so that NetForge gets the same answer as the browser. */
export async function offer(url, referer, more = {}) {
  // Magnet and FTP links have no cookies, and the browser refuses to look for them.
  const jar = /^https?:/.test(url) ? await chrome.cookies.getAll({ url }) : [];
  return { url, referer: referer || null, userAgent: navigator.userAgent, cookies: jar.map((c) => `${c.name}=${c.value}`).join("; "), ...more };
}
