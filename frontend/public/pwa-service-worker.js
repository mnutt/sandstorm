// Keep the fallback in the worker so it works without caching any shell or grain data.
const offlinePage = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="theme-color" content="#191919">
  <title>Sandstorm is unreachable</title>
  <style>
    body {
      margin: 0;
      min-height: 100vh;
      min-height: 100dvh;
      display: grid;
      place-items: center;
      background: #efefef;
      color: #191919;
      font: 1rem/1.5 system-ui, sans-serif;
    }
    main { max-width: 24rem; padding: 2rem; }
    h1 { margin: 0; font-size: 1.65rem; line-height: 1.2; }
    button {
      padding: .75rem 1.5rem;
      background: #191919;
      color: white;
      border: none;
      border-radius: .4rem;
      font: inherit;
      cursor: pointer;
    }
  </style>
</head>
<body>
  <main>
    <h1>Can’t reach Sandstorm</h1>
    <p>Check your connection or try again in a moment. This page will retry automatically
      when you’re back online.</p>
    <button>Try again</button>
  </main>
  <script>
    function retry() { location.reload(); }
    document.querySelector("button").addEventListener("click", retry);
    window.addEventListener("online", retry, { once: true });
  </script>
</body>
</html>`;

// Safari reads the manifest at page load. Serve a separate installation document
// with just the grain manifest, without publishing the user's name or icon.
const pins = new Map();
const pinLifetime = 5 * 60 * 1000;

self.addEventListener("message", (event) => {
  if (event.data?.type !== "prepareGrainPin") return;
  const { grainId, name, icons } = event.data;
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(grainId)) return;

  const key = event.data.key || crypto.randomUUID();
  if (!/^[a-f0-9-]{36}$/.test(key)) return;
  const start = "/grain/" + grainId + "/";
  const manifest = {
    id: start, start_url: start + "?sandstorm-pwa=grain", scope: start, name, short_name: name,
    display: "standalone", icons, theme_color: "#191919", background_color: "#efefef",
  };
  pins.set(key, { manifest, expires: Date.now() + pinLifetime });
  setTimeout(() => getPin(key), pinLifetime);
  event.ports[0]?.postMessage(start + "?sandstorm-pin=" + key);
});

function escapeHtml(text) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;").replaceAll('"', "&quot;");
}

function installPage(pin, key) {
  const { manifest } = pin;
  const name = escapeHtml(manifest.name);
  const icon = escapeHtml(manifest.icons.at(-1).src);
  return new Response(`<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>${name}</title>
  <meta name="apple-mobile-web-app-title" content="${name}">
  <meta name="apple-mobile-web-app-capable" content="yes">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="apple-touch-icon" href="${icon}">
  <link rel="manifest" href="/pwa/${key}.webmanifest">
  <style>
    body { margin: 0; background: #f6f5f8; color: #292330; font: 1rem/1.5 system-ui, sans-serif; }
    main { max-width: 22rem; margin: 10vh auto; padding: 1.5rem; text-align: center; overflow-wrap: anywhere; }
    img { border-radius: 20px; background: white; box-shadow: 0 2px 8px #29233015; }
    h1 { font-size: 1.5rem; line-height: 1.2; margin: 1rem 0; }
    p { color: #665e70; }
    button, a { font: inherit; padding: .75rem 1rem; }
    button { background: #6e3c8e; color: white; border: 0; border-radius: .4rem; cursor: pointer; width: 100%; }
    button:disabled { opacity: .6; }
    a { display: block; color: #542770; margin-top: .5rem; }
  </style>
</head>
<body data-pin="${escapeHtml(JSON.stringify({type:"prepareGrainPin", key, grainId:manifest.id.split("/")[2],
    name:manifest.name, icons:manifest.icons}))}">
  <main>
    <img width="88" height="88" src="${icon}" alt="">
    <h1>${name}</h1>
    <p id="instructions" role="status">Choose Install app or Add to Home Screen from your browser menu. On iPhone or iPad, tap Share first.</p>
    <button id="install" hidden>Install</button>
    <a id="back" href="${manifest.start_url}">Back to grain</a>
  </main>
  <script type="module" src="/src/grain-install.js"></script>
</body>
</html>`, {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "Referrer-Policy": "no-referrer",
      "Content-Security-Policy": "default-src 'self'; img-src data:; object-src 'none'; " +
        "style-src 'unsafe-inline'; script-src 'self'; frame-ancestors 'none'; base-uri 'none'",
    },
  });
}

function getPin(key) {
  const pin = pins.get(key);
  if (pin && pin.expires > Date.now()) return pin;
  pins.delete(key);
  return null;
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (request.method !== "GET" || url.origin !== self.location.origin) return;
  const match = /^\/pwa\/([a-f0-9-]+)\.webmanifest$/.exec(url.pathname);
  if (match) {
    const pin = getPin(match[1]);
    event.respondWith(pin ? new Response(JSON.stringify(pin.manifest), {
      headers: { "Content-Type": "application/manifest+json", "Cache-Control": "no-store" },
    }) : Response.error());
    return;
  }

  if (request.mode !== "navigate" || request.destination !== "document") return;
  const key = url.searchParams.get("sandstorm-pin");
  if (key && /^\/grain\/[a-zA-Z0-9_-]{1,128}\/$/.test(url.pathname)) {
    const pin = getPin(key);
    // A stale installation link should still open the intended grain.
    event.respondWith(pin && pin.manifest.scope === url.pathname ?
        installPage(pin, key) : Response.redirect(url.origin + url.pathname));
    return;
  }

  // Leave downloads, auth flows, embedded apps and other origins to the browser.
  if (!/^\/(?:grains|notifications|(?:account|apps|grain|notification|shared)(?:\/.*)?)?$/.test(url.pathname)) return;

  // Preserve server responses, including redirects and HTTP errors. Reloading the
  // original URL keeps deep links intact without copying them into the page.
  event.respondWith(fetch(request).catch(() => new Response(offlinePage, {
    status: 503,
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "Referrer-Policy": "no-referrer",
      "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; " +
        "script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
    },
  })));
});

// Replace the old shell-only worker even if another grain tab stays open.
self.addEventListener("install", (event) => event.waitUntil(self.skipWaiting()));
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

function activityTarget(url) {
  const origin = self.location.origin;
  return typeof url === "string" && url.startsWith(origin) &&
      /^\/(?:grain\/[a-zA-Z0-9_-]+\/\.sandstorm\/)?notification\/[a-zA-Z0-9_-]+$/.test(url.slice(origin.length));
}

// Browsers without declarative Web Push use the same payload in the worker.
self.addEventListener("push", event => {
  // Only declarative delivery can apply app_badge to a specific installation.
  // A root worker badge write can affect every installed grain on this origin.
  let notification;
  try {
    const payload = event.data?.json();
    if (payload?.web_push === 8030) notification = payload.notification;
  } catch {
    // Even an unrecognized payload must produce a visible notification.
  }

  const data = { navigate: activityTarget(notification?.navigate) ?
    notification.navigate : self.location.origin + "/account" };
  const fallback = () => self.registration.showNotification("Sandstorm", { data });
  event.waitUntil((async () => {
    if (!notification?.title || typeof notification.title !== "string") return fallback();
    try {
      await self.registration.showNotification(notification.title, {
        body: notification.body, tag: notification.tag, data,
        icon: data.navigate.startsWith(self.location.origin + "/grain/") ? undefined : "/pwa-192.png",
      });
    } catch {
      await fallback();
    }
  })());
});

self.addEventListener("pushsubscriptionchange", event => {
  event.waitUntil(self.clients.matchAll({ type: "window" }).then(windows => {
    for (const client of windows) client.postMessage({ type: "pushChanged" });
  }));
});

function clickTarget({ navigate, grainId, path }) {
  if (activityTarget(navigate)) return navigate;
  if (grainId && /^[a-zA-Z0-9_-]+$/.test(grainId)) {
    // Local alerts already displayed by the previous worker.
    const base = self.location.origin + "/grain/" + grainId + "/";
    const url = new URL(base + (path || ""));
    return url.href.startsWith(base) ? url.href : base;
  }

  if (navigate === self.location.origin + "/account") return navigate;
}

self.addEventListener("notificationclick", event => {
  event.notification.close();
  const target = clickTarget(event.notification.data || {});
  if (!target) return;
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    const existing = windows.find(client => client.url === target && client.frameType === "top-level");
    if (existing) {
      try {
        return await existing.focus();
      } catch {
        // The matching tab may have closed since matchAll().
      }
    }

    return self.clients.openWindow(target);
  })());
});
