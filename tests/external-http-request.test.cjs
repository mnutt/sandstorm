// Exercise the Meteor capability's request path with a disposable HTTP peer.
// DNS policy, OAuth exchange, and Cap'n Proto bindings are fixture adapters.
const assert = require("node:assert/strict");
const http = require("node:http");
const { registerHooks } = require("node:module");
const { test } = require("node:test");

test("restored HTTP capabilities check policy at dispatch and isolate call metadata", async t => {
  const received = [];
  const sockets = new Set();
  const listener = http.createServer(async (req, res) => {
    const body = [];
    for await (const part of req) body.push(part);
    sockets.add(req.socket);
    received.push({ method: req.method, path: req.url, headers: req.headers,
      content: Buffer.concat(body).toString() });
    res.setHeader("content-length", 2);
    res.end(req.method === "HEAD" ? undefined : "ok");
  });
  await new Promise((resolve, reject) =>
    listener.once("error", reject).listen(0, "127.0.0.1", resolve));
  t.after(() => { listener.closeAllConnections(); return new Promise(r => listener.close(r)); });

  let driver;
  let refresh;
  let allowed = true;
  let checks = 0;
  let lookups = 0;
  const stubs = {
    "meteor/meteor": { Meteor: { startup: f => f() } },
    "meteor/check": { Match: {}, check() {} },
    "/imports/server/http-helpers": { httpCallAsync: () => refresh() },
    "/imports/server/persistent": { PersistentImpl: class {} },
    "/imports/server/networking": {
      async ssrfSafeLookup() {
        checks++;
        if (!allowed) throw new Error("Denied by fixture policy");
        return { address: "127.0.0.1", family: 4 };
      },
      makePinnedLookup(address, family) {
        return (_host, options, cb) => {
          lookups++;
          if (options.all) cb(null, [{ address, family }]);
          else cb(null, address, family);
        };
      },
    },
    "/imports/db-deprecated": { globalDb: {} },
    "/imports/server/web-session": { responseCodes: { 200: { type: "content", code: "ok" } } },
    "/imports/server/capnp": { default: {
      importSystem: () => ({ ApiSession: { typeId: "fixture" }, WebSession: {
        Context: { headerWhitelist: ["x-sandstorm-app-*"] }, Response: { headerWhitelist: [] },
      } }),
      serialize: () => Buffer.alloc(0), Capability: class { constructor(impl) { return impl; } },
    } },
  };
  globalThis.httpRequestFixtures = stubs;
  globalThis.globalFrontendRefRegistry = { register: r => { driver = r; } };
  globalThis.ServiceConfiguration = { configurations: {
    findOneAsync: async () => ({ clientId: "fixture", secret: "fixture" }),
  } };
  const hooks = registerHooks({
    resolve(id, ctx, next) {
      if (Object.hasOwn(stubs, id)) return { shortCircuit: true, url: "fixture:" + id };
      if (id === "/imports/server/drivers/external-http-response" || id === "/imports/server/header-whitelist") {
        return next(require.resolve("../shell" + id + ".js"), ctx);
      }
      return next(id, ctx);
    },
    load(url, ctx, next) {
      if (!url.startsWith("fixture:")) return next(url, ctx);
      const id = url.slice(8);
      return { shortCircuit: true, format: "module", source: Object.keys(stubs[id]).map(k =>
        'const v_' + k + '=globalThis.httpRequestFixtures[' + JSON.stringify(id) + '].' + k +
        '; export { v_' + k + ' as ' + k + ' };').join('\n') };
    },
  });
  t.after(() => {
    hooks.deregister();
    delete globalThis.httpRequestFixtures;
    delete globalThis.ServiceConfiguration;
    delete globalThis.globalFrontendRefRegistry;
  });
  await import("../shell/imports/server/drivers/external-ui-view.js");

  const { REQUEST_HEADER_WHITELIST } = await import("../shell/imports/server/header-whitelist.js");
  assert.equal(REQUEST_HEADER_WHITELIST.matches("constructor"), false);
  const port = listener.address().port;
  const session = driver.restore({}, {}, {
    url: 'http://fixture.invalid:' + port + '/api/?scope=one%20two', auth: { bearer: "fixture" },
  });
  const controls = { cookies: [{ key: "first", val: "1" }, { key: "second", val: "2" }],
    eTagPrecondition: { exists: null },
    additionalHeaders: [{ name: "X-Sandstorm-App-Option", value: "first" },
      { name: "X-Sandstorm-App-Option", value: "second" }] };
  await session.post("child%20item?q=x%26y", { content: Buffer.from("sample"), mimeType: "text/plain",
    encoding: "identity" }, controls);
  assert.equal(received[0].method, "POST");
  assert.equal(received[0].content, "sample");
  assert.equal(received[0].path, "/api/child%20item?scope=one%20two&q=x%26y");
  assert.equal(received[0].headers.host, "fixture.invalid:" + port);
  assert.equal(received[0].headers.authorization, "Bearer fixture");
  assert.equal(received[0].headers.cookie, "first=1; second=2");
  assert.equal(received[0].headers["if-match"], "*");
  assert.equal(received[0].headers["content-encoding"], "identity");
  assert.equal(received[0].headers["x-sandstorm-app-option"], "first, second");

  allowed = false;
  await assert.rejects(session.get("", {}), /Denied by fixture policy/);
  allowed = true;
  const metadata = await session.get("", {}, true);
  assert.equal(metadata.content.body.bytes.length, 0);
  assert.equal(received.length, 2);
  assert.equal(received[1].method, "HEAD");
  assert.equal(received[1].path, "/api/?scope=one%20two");
  for (const name of ["if-match", "cookie", "x-sandstorm-app-option", "content-encoding"]) {
    assert.equal(received[1].headers[name], undefined);
  }
  assert.equal(checks, 3);
  assert.equal(sockets.size, 1);
  assert.equal(lookups, 1);
  await assert.rejects(session.get("?scope=duplicate", {}), /conflicts/);
  assert.equal(checks, 3);
  await session.get("after-head??parameter=1", {});
  assert.equal(received[2].path, "/api/after-head?scope=one%20two&?parameter=1");
  assert.equal(sockets.size, 1, "HEAD leaves an approved connection reusable");

  const began = Promise.withResolvers();
  const exchanged = Promise.withResolvers();
  refresh = () => { began.resolve(); return exchanged.promise; };
  const oauth = driver.restore({}, {}, {
    url: "https://api.github.com", auth: { refresh: "fixture" },
  });
  const pending = oauth.post("resource", { content: Buffer.from("sample") }, {});
  await began.promise;
  assert.equal(checks, 4);
  allowed = false;
  exchanged.resolve({ data: { access_token: "fixture", expires_in: 100 } });
  await assert.rejects(pending, /Denied by fixture policy/);
  assert.equal(checks, 5);
  assert.equal(received.length, 3);

  allowed = true;
  const base = driver.restore({}, {}, { url: "http://fixture.invalid:" + port + "/api", auth: {} });
  await base.get("??parameter=1", {});
  assert.equal(received[3].path, "/api??parameter=1");
});
