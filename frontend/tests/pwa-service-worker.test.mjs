import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../public/pwa-service-worker.js", import.meta.url), "utf8");
const origin = "https://sandstorm.example";

const offline = async () => { throw new TypeError("offline"); };

function worker(fetch = offline) {
  const handlers = {};
  const self = {
    location: { origin },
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
  assert.equal(manifest.start_url, "/grain/abc/");
  assert.equal(manifest.id, manifest.start_url);
  assert.equal(manifest.scope, manifest.start_url);
  assert.equal((await navigate(path, request)).type, "error");
  const stale = await navigate(url);
  assert.equal(stale.headers.get("location"), origin + "/grain/abc/");
  assert.equal(navigate("/manifest.json", request), undefined);
});
