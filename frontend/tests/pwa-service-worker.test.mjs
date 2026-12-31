import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../public/pwa-service-worker.js", import.meta.url), "utf8");
const origin = "https://sandstorm.example";

const offline = async () => { throw new TypeError("offline"); };

function worker(fetch = offline, overrides = {}) {
  const handlers = {};
  const self = {
    location: { origin },
    ...overrides,
    addEventListener(name, fn) { handlers[name] = fn; },
  };
  runInNewContext(source, { self, URL, Response, fetch, crypto, setTimeout: () => {} });
  return handlers;
}

function navigate(path, overrides = {}, handlers = worker()) {
  let response;
  handlers.fetch({
    request: {
      url: new URL(path, origin).href,
      destination: "document",
      mode: "navigate",
      method: "GET",
      ...overrides,
    },
    respondWith(promise) { response = promise; },
  });
  return response;
}

test("failed shell navigations get a self-contained retry page without link details", async () => {
  for (const path of ["/", "/apps", "/grains", "/notifications", "/grain/example/doc", "/shared/example"]) {
    const response = await navigate(path);
    assert.equal(response.status, 503);
    assert.equal(response.headers.get("cache-control"), "no-store");
    const html = await response.text();
    assert.match(html, /Try again/);
    assert.doesNotMatch(html, /example/);
  }
});

test("the worker leaves other requests alone", () => {
  assert.equal(navigate("/grain/doc", { destination: "iframe" }), undefined);
  assert.equal(navigate("/apps", { method: "POST" }), undefined);
  assert.equal(navigate("/", { mode: "cors" }), undefined);
  assert.equal(navigate("https://other.example/"), undefined);
  for (const path of ["/download-backup/example", "/auth/start", "/login", "/rpc", "/_oauth/github"]) {
    assert.equal(navigate(path), undefined);
  }
});

test("HTTP errors pass through unchanged", async () => {
  const error = new Response("Server error", { status: 500 });
  assert.equal(await navigate("/grains", {}, worker(async () => error)), error);
});

test("a fresh install document declares only the grain identity before scripts run", async () => {
  const handlers = worker();
  const name = 'Files & "notes" </title>';
  let url;
  handlers.message({
    data: {
      type: "prepareGrainPin", grainId: "abc", name,
      icons: [{ src: "data:image/png;base64,abc" }],
    },
    ports: [{ postMessage(value) { url = value; } }],
  });
  assert.match(url, /^\/grain\/abc\/\?sandstorm-pin=[a-f0-9-]+$/);
  const page = await navigate(url, {}, handlers);
  const html = await page.text();
  assert.match(html, /<title>Files &amp; &quot;notes&quot; &lt;\/title&gt;<\/title>/);
  assert.match(html, /apple-mobile-web-app-title/);
  assert.doesNotMatch(html, /manifest.json/);
  const [, path] = html.match(/<link rel="manifest" href="([^"]+)"/);
  const request = { mode: "cors", destination: "manifest" };
  const response = await navigate(path, request, handlers);
  assert.equal(response.headers.get("cache-control"), "no-store");
  const manifest = await response.json();
  assert.equal(manifest.name, name);
  assert.equal(manifest.start_url, "/grain/abc/?sandstorm-pwa=grain");
  assert.equal(manifest.id, "/grain/abc/");
  assert.equal(manifest.scope, manifest.id);
  assert.equal((await navigate(path, request)).type, "error");
  const restarted = worker();
  restarted.message({
    data: JSON.parse(html.match(/data-pin="([^"]+)"/)[1].replaceAll("&quot;", '"')
      .replaceAll("&lt;", "<").replaceAll("&gt;", ">").replaceAll("&amp;", "&")),
    ports: [],
  });
  assert.deepEqual(await (await navigate(path, request, restarted)).json(), manifest);
  const stale = await navigate(url);
  assert.equal(stale.headers.get("location"), origin + "/grain/abc/");
  assert.equal(navigate("/manifest.json", request), undefined);
});

test("push displays the declarative notification through the worker fallback", async () => {
  const notification = {
    title: "Sandstorm", body: "Test", icon: origin + "/pwa-192.png",
    navigate: origin + "/account", tag: "sandstorm-test",
  };
  let displayed;
  const handlers = worker(offline, {
    registration: {
      async showNotification(title, options) { displayed = { title, ...options }; },
    },
  });
  let task;
  handlers.push({
    data: { json: () => ({ web_push: 8030, notification }) },
    waitUntil(promise) { task = promise; },
  });
  await task;
  assert.equal(displayed.title, notification.title);
  assert.equal(displayed.body, notification.body);
  assert.equal(displayed.tag, notification.tag);
  assert.equal(displayed.data.navigate, notification.navigate);
});

test("push clicks focus account settings or open them, never arbitrary URLs", async () => {
  const account = origin + "/account";
  const actions = [];
  const windows = [];
  const handlers = worker(offline, {
    clients: {
      async matchAll() { return windows; },
      async openWindow(url) { actions.push(url); },
    },
  });
  async function click(navigate) {
    let task;
    handlers.notificationclick({
      notification: { data: { navigate }, close() {} },
      waitUntil(promise) { task = promise; },
    });
    await task;
  }
  await click("https://other.example/account");
  await click(origin + "/shared/secret");
  await click(account);
  windows.push({ url: account, frameType: "top-level", focus() { actions.push("focus"); } });
  await click(account);
  const pinned = origin + "/grain/pad/.sandstorm/notification/abc";
  await click(pinned);
  await click(pinned + "/../other");
  await click(origin + "/grain/pad/.sandstorm/notification/abc?bad");
  assert.deepEqual(actions, [account, "focus", pinned]);
});

test("malformed pushes and presentation errors fall back to a private visible alert", async () => {
  for (const data of [null, { json() { throw new SyntaxError(); } },
    { json: () => ({ web_push: 8030, notification: { title: "Rich" } }) }]) {
    const shown = [];
    const handlers = worker(offline, {
      registration: { async showNotification(title, options) {
        if (title === "Rich") throw new Error("Unsupported options");
        shown.push([title, options.data.navigate]);
      } },
    });
    let task;
    handlers.push({ data, waitUntil(p) { task = p; } });
    await task;
    assert.deepEqual(shown, [["Sandstorm", origin + "/account"]]);
  }
});

test("closed windows, local activity and subscription changes", async () => {
  const actions = [];
  const account = origin + "/account";
  const handlers = worker(offline, {
    clients: {
      async matchAll() {
        return [{
          url: account, frameType: "top-level",
          async focus() { throw new Error("closed"); },
          postMessage(message) { actions.push(message.type); },
        }];
      },
      async openWindow(url) { actions.push(url); },
    },
  });
  let task;
  const waitUntil = p => { task = p; };
  handlers.pushsubscriptionchange({ waitUntil });
  await task;
  for (const data of [{ navigate: account }, { grainId: "abc", path: "doc/2" },
    { grainId: "abc", path: "../../shared/secret" }]) {
    handlers.notificationclick({ notification: { data, close() {} }, waitUntil });
    await task;
  }
  assert.deepEqual(actions, ["pushChanged", account, origin + "/grain/abc/doc/2", origin + "/grain/abc/"]);
});

test("activity push opens only a local opaque notification URL", async () => {
  const target = origin + "/notification/abc123";
  let shown;
  let task;
  const opened = [];
  const handlers = worker(offline, {
    clients: {
      async matchAll() { return []; },
      async openWindow(url) { opened.push(url); },
    },
    registration: { async showNotification(title, options) { shown = { title, ...options }; } },
  });
  const waitUntil = p => { task = p; };
  handlers.push({
    data: { json: () => ({ web_push: 8030, notification: { title: "Bob added a comment", body: "Team notes", navigate: target } }) },
    waitUntil,
  });
  await task;
  assert.equal(shown.title, "Bob added a comment");
  assert.equal(shown.body, "Team notes");
  assert.equal(shown.data.navigate, target);
  for (const navigate of [target, target + "/../bad", target + "?secret", "https://elsewhere.example/notification/abc"]) {
    handlers.notificationclick({ notification: { data: { navigate }, close() {} }, waitUntil });
    await task;
  }
  assert.deepEqual(opened, [target]);
  assert.equal((await navigate(target)).status, 503);
});

test("the root worker displays activity without overwriting all installed badges", async () => {
  const badges = [];
  let alerts = 0;
  const handlers = worker(offline, {
    registration: { async showNotification() { alerts++; } },
    navigator: { async setAppBadge(count) {
      badges.push(count);
    } },
  });
  for (const [path, unread] of [
    ["/notification/abc", 5], ["/grain/pad/.sandstorm/notification/def", 1],
    ["/account", undefined],
  ]) {
    let task;
    const notification = { title: "Activity", navigate: origin + path };
    handlers.push({
      data: { json: () => ({ web_push: 8030, notification, app_badge: unread }) },
      waitUntil(promise) { task = promise; },
    });
    await task;
  }
  assert.equal(alerts, 3);
  assert.deepEqual(badges, []);
});
