import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { globalDb, methods } from "./lifecycle-fixture.mjs";

const mocks = new Set(["meteor/meteor", "meteor/check", "meteor/random",
  "meteor/vlasky:galvanized-iron-router", "meteor/ejson",
  "/imports/sandstorm-permissions/permissions", "/imports/server/async-helpers",
  "/imports/server/capnp", "/imports/server/email", "/imports/db-deprecated",
  "/imports/sandstorm-db/db"]);
const hooks = registerHooks({
  resolve(name, context, next) {
    if (mocks.has(name)) {
      return { url: new URL("./lifecycle-fixture.mjs", import.meta.url).href, shortCircuit: true };
    }
    if (name.startsWith("/imports/shared/")) {
      name = new URL("../shell" + name + ".js", import.meta.url).href;
    }
    const result = next(name, context);
    return name.endsWith(".js") ? { ...result, format: "module" } : result;
  },
});
const { createGrainBackup, restoreGrainBackup } = await import("../shell/imports/server/backup.js");
await import("../shell/imports/server/grain-server.js");
hooks.deregister();

const { stdout: raw } = await promisify(execFile)("lean", ["--run", "GrainLifecycle.lean"],
    { cwd: import.meta.dirname });
const suite = JSON.parse(raw);
assert.equal(suite.versions.length, 64);
assert.equal(suite.references.length, 216);
assert.equal(suite.deletions.length, 12);
if (process.argv[2] === "--export") writeFileSync(process.argv[3], raw);

const user = { _id: "owner" };
function fixture(version, source, dev = false) {
  const events = [];
  let grain;
  const pkg = { _id: "pkg", appId: "app", status: "ready",
    manifest: { appVersion: version } };
  globalDb.collections = {
    grains: {
      async insertAsync(row) {
        grain = row;
        events.push(["insert", row.packageId, row.appVersion]);
      },
      async findOneAsync() { return { ...grain }; },
    },
    apiTokens: { find() { return { async fetchAsync() { return []; } }; } },
    devPackages: { async findOneAsync() { return dev ? pkg : undefined; } },
    userActions: { async findOneAsync() { return { packageId: pkg._id, appVersion: version }; } },
    packages: { async findOneAsync() { return pkg; } },
    fileTokens: { async insertAsync() {}, async findOneAsync() { return {}; }, async removeAsync() {} },
  };
  globalThis.globalBackend = {
    cap: () => ({
      async restoreGrain() { return { info: { appId: "app", appVersion: source } }; },
      async backupGrain(id, owner, key, info) { events.push(["backup", info.appVersion]); },
      async deleteBackup() { events.push(["cleanup"]); },
    }),
    async deleteGrain(id, owner) { events.push(["delete", id, owner]); },
  };
  return events;
}

test("restores and subsequent backups match all 64 Lean version pairs", async () => {
  for (const row of suite.versions) {
    const { version, source } = row;
    const label = JSON.stringify(row);
    const events = fixture(version, source);
    const restore = restoreGrainBackup("backup", user);
    if (row.restore) {
      assert.equal(await restore, "grain", label);
      assert.deepEqual(events, [["insert", "pkg", version], ["cleanup"]], label);
      await createGrainBackup("owner", "grain");
      assert.deepEqual(events.at(-1), ["backup", version], label);
    } else {
      await assert.rejects(restore, { error: 500 }, label);
      assert.deepEqual(events, [["delete", "grain", "owner"], ["cleanup"]], label);
    }
  }
});

test("an old backup can skip releases and uses the installed package version", async () => {
  const events = fixture(5, 0);
  const pkg = await globalDb.collections.packages.findOneAsync();
  pkg.manifest.minUpgradableAppVersion = 3;
  globalDb.collections.userActions.findOneAsync = async () => ({ packageId: "pkg", appVersion: 1 });
  await restoreGrainBackup("backup", user);
  assert.deepEqual(events, [["insert", "pkg", 5], ["cleanup"]]);
});

test("a transfer arriving before installation keeps the assigned package version", async () => {
  const info = { appId: "app", appVersion: 3, packageId: "moving" };
  for (const source of [2, 3, 4]) {
    const events = fixture(5, source);
    globalDb.collections.userActions.findOneAsync = globalDb.collections.packages.findOneAsync =
        async () => undefined;
    const restore = restoreGrainBackup("backup", user, info);
    if (source <= 3) {
      await restore;
      assert.deepEqual(events, [["insert", "moving", 3], ["cleanup"]]);
      await createGrainBackup("owner", "grain");
      assert.deepEqual(events.at(-1), ["backup", info.appVersion]);
    } else {
      await assert.rejects(restore, { error: 500 });
      assert.deepEqual(events, [["delete", "grain", "owner"], ["cleanup"]]);
    }
  }
});

test("a dev package restores using its actual package ID", async () => {
  const events = fixture(5, 3, true);
  await restoreGrainBackup("backup", user);
  assert.deepEqual(events, [["insert", "pkg", 5], ["cleanup"]]);
});

test("newGrain waits for the initial startup before reporting success", async () => {
  const events = fixture(5, 3);
  const start = Promise.withResolvers();
  globalThis.globalBackend.startGrainInternal = () => start.promise;
  let complete = false;
  const result = methods.newGrain.call({ userId: user._id }, "pkg", {}, "title")
      .then(id => { complete = true; return id; });
  await setImmediate();
  const early = complete;
  start.resolve({ supervisor: { close() { events.push(["close"]); } } });
  assert.equal(await result, "grain");
  assert.equal(early, false);
  assert.deepEqual(events, [["insert", "pkg", 5], ["close"]]);
});

test("newGrain reports startup failure and keeps the row for possibly written data", async () => {
  const events = fixture(5, 3);
  globalThis.globalBackend.startGrainInternal = async () => { throw new Error("startup failed"); };
  await assert.rejects(methods.newGrain.call({ userId: user._id }, "pkg", {}, "title"), /startup failed/);
  assert.deepEqual(events, [["insert", "pkg", 5]]);
});
