// Exercise the production router and discovery writes using a private Mongo replica set.
// The grain, Meteor observer delivery, and Cap'n Proto marshalling are in-process adapters.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { createHash } = require("node:crypto");
const { once } = require("node:events");
const fs = require("node:fs/promises");
const { registerHooks } = require("node:module");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || path.resolve(__dirname, "../build/dev");
const { MongoClient } = require(path.join(build,
    "shell-build/bundle/programs/server/npm/node_modules/meteor/npm-mongo/node_modules/mongodb"));

test("Meteor API admission and discovery", async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "meteor-api-"));
  const listener = net.createServer().listen(0, "127.0.0.1");
  await once(listener, "listening");
  const port = listener.address().port;
  await new Promise(resolve => listener.close(resolve));
  const host = "127.0.0.1:" + port;
  const child = spawn(path.join(build, "bundle/bin/mongod7"), ["--dbpath", dir, "--replSet", "fixture",
    "--port", String(port), "--bind_ip", "127.0.0.1", "--nounixsocket", "--wiredTigerCacheSizeGB", "0.25"],
    { stdio: "ignore" });
  const client = new MongoClient("mongodb://" + host + "/?directConnection=true");
  t.after(async () => {
    await client.close();
    if (child.exitCode === null) {
      const exited = once(child, "exit");
      child.kill();
      await exited;
    }
    await fs.rm(dir, { recursive: true, force: true });
  });
  const admin = client.db("admin");
  assert.equal((await admin.command({ serverStatus: 1 })).pid, child.pid);
  await admin.command({ replSetInitiate: { _id: "fixture", members: [{ _id: 0, host }] } });
  while (!(await admin.command({ hello: 1 })).isWritablePrimary) await new Promise(r => setTimeout(r, 25));
  const db = client.db("fixture");
  const tokens = db.collection("apiTokens");
  const hosts = db.collection("apiHosts");
  const hash = id => createHash("sha256").update(id).digest("base64");

  await t.test("paired inserts roll back, removal preserves independent pairs, upgrade withdraws orphans", async () => {
    const { insertDiscovery, removeApiTokens, withdrawOrphanDiscovery } = await import(
        "../shell/imports/sandstorm-db/api-discovery.mjs");
    const insert = (id, host = id, group) => insertDiscovery(client, tokens, hosts,
        { _id: id, hasApiHost: true, group }, { _id: host, hash2: hash(id) });
    await insert("keep");
    await assert.rejects(insert("duplicate", "keep"), { code: 11000 });
    assert.equal(await tokens.countDocuments({ _id: "duplicate" }), 0);
    await insert("remove", "remove", "selected");
    // Insert another matching pair after the transaction selected its rows.
    let inserted = false;
    const concurrent = { collection(name) {
      if (name !== "apiHosts") return db.collection(name);
      return { async deleteMany(...args) {
        if (!inserted) {
          inserted = true;
          await insert("other", "other", "selected");
        }
        return hosts.deleteMany(...args);
      } };
    } };
    await removeApiTokens(client, concurrent, { group: "selected" });
    assert.equal(inserted, true);
    assert.equal(await hosts.countDocuments({ _id: "remove" }), 0);
    await hosts.insertOne({ _id: "orphan", hash2: hash("no-token") });
    await withdrawOrphanDiscovery(client, db);
    await withdrawOrphanDiscovery(client, db);
    assert.deepEqual(await hosts.distinct("_id"), ["keep", "other"]);
    assert.deepEqual(await tokens.distinct("_id"), ["keep", "other"]);
  });

  let guestObserver, stopped, released, failure, uiToken, denyFinalProof;
  const calls = [];
  let lastMailContext;
  const raw = { castAs() { return view; }, close() {} };
  const view = { close() {}, castAs() { return this; }, getViewInfo: async () => ({}),
    addRequirements(_requirements, observer) {
      observer.dropWhenRevoked({ close() { released = true; } });
      return { cap: this };
    },
    async newSession(_user, _context, type) {
      calls.push(type);
      if (type === "api" && failure) throw failure;
      return { session: raw };
    } };
  const globalDb = { collections: {
    apiTokens: { rawCollection: () => tokens },
    sessions: { updateAsync: async () => {}, find: () => ({ async observeAsync(callbacks) {
      callbacks.added({ _id: "ui", grainId: "g", hashedToken: uiToken, tabId: "aa" });
      return { stop() {} };
    } }) },
    settings: { rawCollection: () => db.collection("settings"), find: () => ({
      async observeAsync(callbacks) {
        guestObserver = callbacks;
        const setting = await db.collection("settings").findOne({ _id: "organizationSettings" });
        if (setting) callbacks.added(setting);
        return { stop() { stopped = true; } };
      },
    }) },
    grains: { findOneAsync: async () => ({ packageId: "p", userId: "owner" }), updateAsync: async () => {} },
    packages: { findOneAsync: async () => ({ status: "ready" }) },
  } };
  const Capnp = { serialize: () => Buffer.alloc(0), importSystem: () => ({
    ApiSession: { typeId: "api" }, WebSession: { typeId: "web" },
  }), Capability: class { constructor(impl) { return impl; } } };
  const Meteor = { settings: {}, Error: class extends Error {
    constructor(code, reason) { super(reason); this.error = code; }
  }, setTimeout, clearTimeout, publish() {}, methods() {} };
  const stubs = { "meteor/meteor": { Meteor }, "meteor/mongo": { MongoInternals: {
    defaultRemoteCollectionDriver: () => ({ mongo: { client, db } }),
  } }, "meteor/check": { Match: { Where() {} }, check() {} }, "meteor/random": { Random: {} },
  "/imports/server/async-helpers": { inMeteor: fn => Promise.resolve().then(fn) },
  "/imports/sandstorm-identicons/helpers": { iconSrcForPackage() {} },
  "/imports/shared/collection-utils": { omit: row => row, findWhere() {},
    pick: (row, ...keys) => Object.fromEntries(keys.map(key => [key, row[key]])) }, "/imports/server/capnp": { default: Capnp },
  "meteor/accounts-base": { Accounts: {} }, "/imports/sandstorm-identicons/identicon": { default: class {} },
  "/imports/sandstorm-db/db": { SandstormDb: class { static periodicCleanup() {} } },
  "/imports/db-deprecated": { globalDb }, "/imports/sandstorm-permissions/permissions": {
    atDeadline() {}, SandstormPermissions: { prepareGrainOpen: async () => ({}),
      grainPermissionsAsync: async (_db, _vertex, _info, _observe, _admission, session) =>
          ({ permissions: session && denyFinalProof ? null : [true], recheck: async tx => { assert.ok(tx.inTransaction()); return Infinity; } }) },
  }, "/imports/server/web-session": { responseCodes: { 403: true } },
  "/imports/server/hack-session": { makeHackSessionContext(grainId, sessionId, accountId, tabId, mailOrigin) {
    lastMailContext = { grainId, sessionId, accountId, mailOrigin };
    return lastMailContext;
  } } };
  globalThis.gatewayTestModules = stubs;
  globalThis.globalBackend = { useGrain: async (_id, use) => use({ getMainView: () => ({ view }) }),
    updateLastActive: async () => {} };
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (specifier === "./db" && context.parentURL.endsWith("/sandstorm-db/profile.js")) specifier = "/imports/sandstorm-db/db";
      return stubs[specifier] ? { url: "fixture:" + specifier, shortCircuit: true } : next(specifier, context);
    },
    load(url, context, next) {
      if (!url.startsWith("fixture:")) return next(url, context);
      const key = url.slice(8);
      const obj = "globalThis.gatewayTestModules[" + JSON.stringify(key) + "]";
      const source = stubs[key].default ? "export default " + obj + ".default" :
          "export const {" + Object.keys(stubs[key]).join(",") + "} = " + obj;
      return { format: "module", shortCircuit: true, source };
    },
  });
  t.after(() => { hooks.deregister(); delete globalThis.gatewayTestModules; delete globalThis.globalBackend; });
  const { makeGatewayRouter } = await import("../shell/imports/server/gateway-router.js");
  const router = makeGatewayRouter();
  await t.test("first use follows admission, fallback is explicit, guest changes revoke the cached session", async () => {
    const deadline = new Date(Date.now() + 60000);
    const id = hash("guest");
    await tokens.insertOne({ _id: id, grainId: "g", expiresIfUnused: deadline });
    failure = Object.assign(new Error("app failed"), { kjType: "failed" });
    await assert.rejects(router.openApiSession("guest", {}), failure);
    assert.deepEqual(calls, ["api"]);
    assert.deepEqual((await tokens.findOne({ _id: id })).expiresIfUnused, deadline);
    failure = null;
    denyFinalProof = true;
    assert.deepEqual(await router.openApiSession("guest", {}), { denialStatus: 403 });
    assert.deepEqual((await tokens.findOne({ _id: id })).expiresIfUnused, deadline);
    denyFinalProof = false;
    failure = Object.assign(new Error("expected WebSession; Unsupported session type."), { kjType: "failed" });
    stopped = released = false;
    assert.ok((await router.openApiSession("guest", {})).session);
    assert.deepEqual(calls, ["api", "api", "api", "web"]);
    assert.equal((await tokens.findOne({ _id: id })).expiresIfUnused, undefined);
    assert.equal(released, false);
    guestObserver.changed({ value: { disallowGuests: true } });
    await Promise.resolve();
    assert.ok(stopped && released);
  });
  await t.test("denied policy preserves first use and browser admission consumes it", async () => {
    uiToken = hash("ui-guest");
    const deadline = new Date(Date.now() + 60000);
    await tokens.insertOne({ _id: uiToken, grainId: "g", expiresIfUnused: deadline });
    const settings = db.collection("settings");
    await settings.insertOne({ _id: "organizationSettings", value: { disallowGuests: true } });
    assert.deepEqual(await router.openApiSession("ui-guest", {}), { denialStatus: 403 });
    assert.deepEqual((await tokens.findOne({ _id: uiToken })).expiresIfUnused, deadline);
    await settings.deleteOne({ _id: "organizationSettings" });
    failure = null;
    const opened = await router.openUiSession("ui", {});
    assert.ok(opened.session);
    assert.equal((await tokens.findOne({ _id: uiToken })).expiresIfUnused, undefined);
    guestObserver.changed({ value: { disallowGuests: true } });
    await Promise.resolve();
  });
  await t.test("outgoing mail binds quota to the current sender, grain and original web session", async t => {
    const { admitGrainMail } = await import("../shell/imports/server/grain-mail.js");
    const users = db.collection("users"), sessions = db.collection("sessions");
    const grains = db.collection("grains");
    const { chargeMailAllowance } = await import("../shell/imports/sandstorm-db/mail-allowance.mjs");
    const adapter = { collections: { ...globalDb.collections,
      users: { rawCollection: () => users }, grains: { rawCollection: () => grains },
      sessions: { rawCollection: () => sessions } },
      incrementDailySentMailCount: (owner, session, until) => chargeMailAllowance(users, owner, session, until) };
    Meteor.isServer = true;
    globalThis.Npm = { require };
    process.env.ROOT_URL ||= "http://fixture.invalid";
    await import("../shell/imports/sandstorm-db/profile.js");
    await users.insertMany([{ _id: "owner", loginCredentials: [{id:"credential"}], nonloginCredentials: [] },
      { _id: "credential", unverifiedEmail: "owner@example.test" }]);
    await grains.insertOne({ _id: "g", userId: "owner", publicId: "box" });
    await sessions.insertOne({ _id: "ui", hashedToken: uiToken, grainId: "g" });
    assert.ok((await router.openUiSession("ui", {})).session);
    const original = lastMailContext;
    t.after(() => original.mailOrigin.observer.invalidate());
    const charge = (sender, context = original) => admitGrainMail(adapter, context, "box", sender);
    await assert.rejects(charge("owner@example.test"), { error: 403 });
    await users.updateOne({ _id: "credential" }, { $set: {
      services: { google: { email: "owner@example.test", verified_email: "false" } } } });
    await assert.rejects(charge("owner@example.test"), { error: 403 });
    await users.updateOne({ _id: "credential" }, { $set: { services: { email: { email: "owner@example.test" } } } });
    await charge("owner@example.test");
    await tokens.updateOne({ _id: uiToken }, { $set: { forSharing: true } });
    await assert.rejects(charge(undefined), { error: 403 });
    await tokens.updateOne({ _id: uiToken }, { $unset: { forSharing: 1 } });
    await users.updateOne({ _id: "credential" }, { $unset: { "services.email": 1 } });
    await assert.rejects(charge("owner@example.test"), { error: 403 });
    const expired = { ...original, mailOrigin: { ...original.mailOrigin, recheck: async () => Date.now() - 1 } };
    await assert.rejects(charge(undefined, expired));
    // A valid mailbox authority remains independent of a closed web session.
    await sessions.deleteOne({ _id: "ui" });
    await assert.rejects(charge(undefined), { error: 403 });
    const mailbox = { grainId: "g", mailOrigin: { mailbox: { owner: "owner", publicId: "box" } } };
    await charge(undefined, mailbox);
    await grains.updateOne({ _id: "g" }, { $set: { trashed: true } });
    await assert.rejects(charge(undefined, mailbox), { error: 403 });
    assert.equal((await users.findOne({ _id: "owner" })).dailySentMailCount, 2);
  });
  await t.test("keepalive requires a scalar string grainId", async () => {
    for (const [key, grainId, valid] of [["scalar", "g", true], ["array", ["g"], false], ["null", null, false]]) {
      await tokens.insertOne({ _id: hash(key), grainId });
      assert.deepEqual(await router.keepaliveApiToken(key, 1000), { valid });
    }
  });
});
