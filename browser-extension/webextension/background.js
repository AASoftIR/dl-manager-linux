// FlowTransfer WebExtension — reference integration (Firefox & Chromium).
const api = typeof browser !== "undefined" ? browser : chrome;
const HOST = "io.github.flowtransfer.host";

async function cookieHeaderFor(url) {
  try {
    const cookies = await api.cookies.getAll({ url });
    return cookies.map(c => `${c.name}=${c.value}`).join("; ") || undefined;
  } catch { return undefined; }
}

function sendToFlowTransfer(req) {
  return new Promise(resolve => {
    const port = api.runtime.connectNative(HOST);
    port.onMessage.addListener(resp => { resolve(resp); port.disconnect(); });
    port.onDisconnect.addListener(() => resolve({ ok: false, error: "native host unavailable" }));
    port.postMessage(req);
  });
}

async function enqueue(url, tab, extra = {}) {
  if (!url) return;
  const resp = await sendToFlowTransfer({
    action: "add",
    url,
    referrer: tab?.url,
    cookies: await cookieHeaderFor(url),
    user_agent: navigator.userAgent,
    title: tab?.title,
    ...extra,
  });
  if (!resp.ok) {
    // Fall back to the URL scheme (works without native messaging)
    api.tabs.create({ url: `flowtransfer://add?url=${encodeURIComponent(url)}&interactive=1`, active: false });
  }
}

api.runtime.onInstalled.addListener(() => {
  api.contextMenus.create({ id: "ft-link", title: "Download link with FlowTransfer", contexts: ["link"] });
  api.contextMenus.create({ id: "ft-media", title: "Download media with FlowTransfer", contexts: ["video", "audio", "image"] });
  api.contextMenus.create({ id: "ft-page", title: "Download page media with FlowTransfer (yt-dlp)", contexts: ["page"] });
  api.contextMenus.create({ id: "ft-page-interactive", title: "Open in FlowTransfer…", contexts: ["page", "link"] });
});

api.contextMenus.onClicked.addListener((info, tab) => {
  switch (info.menuItemId) {
    case "ft-link": return enqueue(info.linkUrl, tab, { mode: "auto" });
    case "ft-media": return enqueue(info.srcUrl, tab, { mode: "http" });
    case "ft-page": return enqueue(info.pageUrl, tab, { mode: "media" });
    case "ft-page-interactive": return enqueue(info.linkUrl || info.pageUrl, tab, { interactive: true });
  }
});

// Optional: intercept browser downloads larger than a threshold (opt-in in options).
api.downloads.onCreated.addListener(async item => {
  const { intercept = false, minSizeMB = 20 } = await api.storage.local.get(["intercept", "minSizeMB"]);
  if (!intercept) return;
  if (item.fileSize > 0 && item.fileSize < minSizeMB * 1024 * 1024) return;
  if (!/^https?:/.test(item.url)) return;
  await api.downloads.cancel(item.id).catch(() => {});
  await api.downloads.erase({ id: item.id }).catch(() => {});
  enqueue(item.finalUrl || item.url, undefined, { filename: item.filename?.split("/").pop(), referrer: item.referrer });
});
