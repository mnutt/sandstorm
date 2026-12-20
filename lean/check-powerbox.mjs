import { execFile } from "node:child_process";
import { promisify } from "node:util";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { publications } from "./powerbox-fixture.mjs";

const mocks = new Set(["meteor/meteor", "meteor/check", "/imports/shared/collection-utils",
  "/imports/sandstorm-permissions/permissions", "/imports/server/capnp"]);
const hooks = registerHooks({
  resolve(name, context, next) {
    if (mocks.has(name)) {
      return { url: new URL("./powerbox-fixture.mjs", import.meta.url).href, shortCircuit: true };
    }
    const result = next(name, context);
    return name.endsWith(".js") ? { ...result, format: "module" } : result;
  },
});
await import("../shell/imports/sandstorm-ui-powerbox/powerbox-server.js");
hooks.deregister();

async function publish(query, provisions, frontend = () => []) {
  const grain = { _id: "sample", cachedViewInfo: { matchRequests: provisions } };
  const db = {
    userApiTokens() { return { async fetchAsync() { return []; } }; },
    collections: { grains: { find() { return { async fetchAsync() { return [grain]; } }; } } },
  };
  const results = [];
  const packed = query.map(d => Buffer.from(JSON.stringify(d)).toString("base64"));
  return new Promise((resolve, reject) => {
    publications.powerboxOptions.call({
      userId: "user",
      connection: { sandstormDb: db, frontendRefRegistry: { query: (db, user, tag) => frontend(tag) } },
      added(_, id, option) { results.push(option); },
      ready() { resolve(results); },
      error: reject,
    }, "request", packed);
  });
}

const file = { tags: [{ id: "file" }] };
const video = { tags: [...file.tags, { id: "mime", value: "video" }] };
const exceptVideo = { ...video, quality: "unacceptable" };
for (const query of [[file, exceptVideo], [exceptVideo, file]]) {
  assert.deepEqual(await publish(query, [video]), [], "exclude the more specific video type");
}
const [selected] = await publish([{ ...file, quality: "preferred" }], [file]);
assert.equal(selected.matchQuality, "preferred");

// UI view and hosted candidates for the same grain must keep separate quality.
const asView = tag => tag.id === "file" ? [{
  _id: "grain-sample", grainId: "sample", uiView: {},
}] : [];
const [view] = await publish([file, exceptVideo], [video], asView);
assert.ok(view.uiView && !view.hostedObject);
const ui = () => [{ _id: "same", frontendRef: { item: true } }];
for (const query of [[file, exceptVideo], [exceptVideo, file]]) {
  assert.deepEqual(await publish(query, [], ui), []);
}
assert.equal((await publish([file, { ...video, quality: "preferred" }], [], ui))[0].matchQuality,
    "preferred");
assert.deepEqual(await publish([video], [exceptVideo]), []);
assert.equal((await publish([file], [{ ...file, quality: "preferred" }]))[0].matchQuality,
    "acceptable");

const patterns = [[], ["file"], ["file", "mime"], ["file", "video"], ["image"], ["video", "image"]]
    .map(tags => tags.map(id => ["file", "mime"].includes(id) ? { id } : { id: "mime", value: id }));
const { stdout } = await promisify(execFile)("lean", ["--run", "Powerbox.lean"],
    { cwd: import.meta.dirname });
const cases = stdout.trim().split("\n");
assert.equal(cases.length, 1944);
for (const row of cases) {
  const [p, a, b, x, y, expected, offered] = row.split(" ").map(value => value.split(".").at(-1));
  const pair = [{ tags: patterns[a], quality: x }, { tags: patterns[b], quality: y }];
  const single = [{ tags: patterns[p] }];
  const result = await publish(pair, single);
  assert.deepEqual(result.map(o => o.matchQuality), expected === "unacceptable" ? [] : [expected], row);
  const providers = await publish(single, pair);
  assert.deepEqual(providers.map(o => o.matchQuality),
      offered === "true" ? ["acceptable"] : [], "provider alternatives " + row);
}
console.log(`Powerbox publication matched ${cases.length * 2} Lean cases.`);
