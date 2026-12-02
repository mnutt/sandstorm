import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { httpAuthorization } from "../shell/imports/server/drivers/http-authorization.mjs";

test("concurrent HTTP requests share refreshes through expiry and recover after a transient failure", async () => {
  let time = 0;
  let calls = 0;
  const auth = httpAuthorization({ refresh: "fixture" }, async token => {
    assert.equal(token, "fixture");
    if (++calls === 2) throw new Error("temporarily unavailable");
    return { access_token: "issued-" + calls, expires_in: 1 };
  }, () => time);

  const [first, concurrent] = await Promise.all([auth.get(), auth.get()]);
  assert.equal(first, concurrent);
  assert.equal(first.header, "Bearer issued-1");
  time = 999;
  assert.equal(await auth.get(), first);
  time = 1000;
  const failed = await Promise.allSettled([auth.get(), auth.get()]);
  assert.deepEqual(failed.map(result => result.reason.message),
      ["temporarily unavailable", "temporarily unavailable"]);
  assert.equal((await auth.get()).header, "Bearer issued-3");
});

test("401 forgets its own cached authorization; older requests cannot evict the replacement", async () => {
  let calls = 0;
  const auth = httpAuthorization({ refresh: "fixture" }, async () => {
    ++calls;
    return { access_token: "same-token", expires_in: 60 };
  });
  const first = await auth.get();
  auth.reject(first);
  assert.equal(calls, 1);
  const replacement = await auth.get();
  assert.notEqual(replacement, first);
  auth.reject(first);
  assert.equal(await auth.get(), replacement);
  assert.equal(calls, 2);
});

test("tokens without a positive lifetime are shared only by concurrent callers", async () => {
  for (const expires_in of [undefined, 0, -1]) {
    let calls = 0;
    const auth = httpAuthorization({ refresh: "fixture" }, async () =>
      ({ access_token: String(++calls), expires_in }));
    const [first, concurrent] = await Promise.all([auth.get(), auth.get()]);
    assert.equal(first, concurrent);
    assert.equal((await auth.get()).header, "Bearer 2");
  }
});

test("malformed refresh responses can be retried and static authorization needs no refresh", async () => {
  let calls = 0;
  const auth = httpAuthorization({ refresh: "fixture" }, async () =>
    ({ access_token: ++calls === 1 ? "" : "valid", expires_in: 60 }));
  await assert.rejects(auth.get(), /Invalid OAuth access token/);
  assert.equal((await auth.get()).header, "Bearer valid");
  for (const [value, header] of [
    [{}, undefined], [{ bearer: "fixture" }, "Bearer fixture"],
    [{ basic: { username: "a", password: "b" } }, "Basic YTpi"],
  ]) {
    const auth = httpAuthorization(value, assert.fail);
    const fixed = await auth.get();
    assert.equal(fixed.header, header);
    auth.reject(fixed);
    assert.equal(await auth.get(), fixed);
  }
});

// Exercise the pinned-fetch loop without opening a socket.
async function fixtureHttp(t) {
  const modules = {
    "meteor/meteor": "export const Meteor = {};",
    "/imports/constants": "export const SPECIAL_IPV4_ADDRESSES = [], SPECIAL_IPV6_ADDRESSES = [];",
    "ip-address": "export class Address4 {} export class Address6 {}",
    undici: `export class Agent { async close() {} } export { Agent as ProxyAgent };
      export const fetch = (...args) => globalThis.fixtureTokenFetch(...args);`,
  };
  const originalProxy = process.env.HTTPS_PROXY;
  process.env.HTTPS_PROXY = "http://proxy.example";
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (specifier === "/imports/server/networking") {
        return { url: new URL("../shell/imports/server/networking.js", import.meta.url).href, shortCircuit: true };
      }
      if (Object.hasOwn(modules, specifier)) return { url: "fixture:" + specifier, shortCircuit: true };
      return next(specifier, context);
    },
    load(url, context, next) {
      return url.startsWith("fixture:")
        ? { format: "module", source: modules[url.slice(8)], shortCircuit: true } : next(url, context);
    },
  });
  t.after(() => {
    hooks.deregister();
    if (originalProxy === undefined) delete process.env.HTTPS_PROXY;
    else process.env.HTTPS_PROXY = originalProxy;
    delete globalThis.fixtureTokenFetch;
  });
  const { httpCallAsync } = await import("../shell/imports/server/http-helpers.js");
  return options => httpCallAsync("POST", "https://provider.example/token", {
    ssrfSafeDb: {}, redirect: "error", content: "fixture", ...options,
  });
}

test("a credential POST rejects redirects before issuing another request", async t => {
  const post = await fixtureHttp(t);
  for (const status of [301, 302, 303, 307, 308]) {
    let calls = 0;
    globalThis.fixtureTokenFetch = async (url, init) => {
      ++calls;
      assert.equal(url, "https://provider.example/token");
      assert.equal(init.method, "POST");
      assert.equal(init.redirect, "manual");
      return new Response(null, { status, headers: { location: "/next" } });
    };
    await assert.rejects(post(), /redirect disallowed/);
    assert.equal(calls, 1);
  }
});

test("limited token responses reject at headers or as soon as streamed bytes exceed the limit", async t => {
  const post = await fixtureHttp(t);
  let pulls = 0, canceled = false;
  function response(chunks, init) {
    pulls = 0;
    canceled = false;
    globalThis.fixtureTokenFetch = async () => new Response(new ReadableStream({
      pull(controller) {
        ++pulls;
        if (chunks.length) controller.enqueue(Buffer.from(chunks.shift()));
        else controller.close();
      },
      cancel() { canceled = true; },
    }, { highWaterMark: 0 }), init);
  }

  response(["irrelevant"], { status: 401 });
  await assert.rejects(post({ maxResponseBytes: 2 }), /status 401/);
  assert.equal(pulls, 0);
  assert.equal(canceled, true);

  response(["irrelevant"], { headers: { "content-length": "3" } });
  await assert.rejects(post({ maxResponseBytes: 2 }), /byte limit/);
  assert.equal(pulls, 0);
  assert.equal(canceled, true);

  response(["{", "}", "!", "unread"], {});
  await assert.rejects(post({ maxResponseBytes: 2 }), /byte limit/);
  assert.equal(canceled, true);
  assert.equal(pulls, 3);

  response(["{", "}"], {});
  assert.deepEqual((await post({ maxResponseBytes: 2 })).data, {});

  response(["legacy error detail"], { status: 401 });
  await assert.rejects(post(), err => err.response.content === "legacy error detail");
});
