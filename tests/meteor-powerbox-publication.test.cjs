// Exercise the production router and discovery writes using a private Mongo replica set.
// The grain, Meteor observer delivery, and Cap'n Proto marshalling are in-process adapters.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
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

test("Meteor Powerbox publication and restore", async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "meteor-powerbox-"));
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
  const mongo = require(path.join(build,
      "shell-build/bundle/programs/server/npm/node_modules/meteor/npm-mongo/node_modules/mongodb"));
  const sessions = db.collection("sessions"), tokens = db.collection("apiTokens");
  const graph = new Set(["receiver", "target"]);
  const collections = Object.fromEntries(["sessions", "apiTokens", "grains", "users"].map(name => [name, {
    rawCollection: () => db.collection(name),
    findOneAsync: selector => db.collection(name).findOne(typeof selector === "string" ? { _id: selector } : selector),
    insertAsync: row => db.collection(name).insertOne(row),
  }]));
  const globalDb = { collections, getGrainAsync: id => collections.grains.findOneAsync(id),
    getOrGenerateIdentityId: async () => "identity", getDenormalizedGrainInfo: async () => ({}) };
  const methods = {};
  const Meteor = { methods: obj => Object.assign(methods, obj), publish() {}, startup() {}, onConnection() {},
    Error: class extends Error { constructor(code, reason) { super(reason); this.error = code; } } };
  let invalidate, stopped = 0, rejectPublication = false;
  const SandstormPermissions = {
    requirementsSatisfied: async (_db, _req, tx) => !tx || !rejectPublication,
    observeRequirements: async (_db, _req, callback) => {
      invalidate = callback;
      return { permissions: [], observeHandle: { stop: () => { ++stopped; } } };
    },
    grainPermissionsAsync: async (_db, vertex, _view, _callback, _admission, tx) => {
      assert.ok(tx.inTransaction());
      return { permissions: graph.has((vertex.grain || vertex.token)._id) ? [] : null };
    },
  };
  const Capnp = { Capability: class { constructor(impl) { return impl; } },
    connect: () => ({ restore() {} }), importSystem: () => ({ UiView: { typeId: "view" } }),
    serializePacked: () => Buffer.from("descriptor"), serialize: () => Buffer.alloc(0),
    parse: () => ({ title: "Chosen title" }), chacha20: (bytes) => Buffer.from(bytes) };
  const registry = { register() {} };
  globalThis.globalFrontendRefRegistry = registry;
  let providerLive = true;
  const stub = { "meteor/meteor": { Meteor }, "meteor/oauth": { OAuth: {} }, "meteor/accounts-base": { Accounts: {} },
    "/imports/server/rust-shell-oauth": { oauthProvider() {}, oauthEnabled() {}, startOAuth() {}, finishOAuth() {}, cancelOAuth() {} },
    "/imports/server/accounts/email-token/token-server": { createAndEmailTokenForUser() {}, linkEmailCredentialForAccount() {} }, "meteor/mongo": { MongoInternals: {
    defaultRemoteCollectionDriver: () => ({ mongo: { client } }), NpmModules: { mongodb: { module: mongo } },
  } }, "meteor/check": { check() {}, Match: { OneOf() {}, ObjectIncluding: x => x } },
  "meteor/random": { Random: { secret: randomUUID } },
  "/imports/shared/collection-utils": { deepEqual: require("node:util").isDeepStrictEqual,
    pick: (row, ...keys) => Object.fromEntries(keys.filter(k => k in row).map(k => [k, row[k]])), findWhere() {} },
  "/imports/server/async-helpers": { inMeteor: fn => fn() }, "/imports/server/capnp": { default: Capnp },
  "/imports/server/frontend-ref": { globalFrontendRefRegistry: registry }, "/imports/server/networking": { ssrfSafeLookup() {} },
  "/imports/sandstorm-db/db": { SandstormDb: class {} }, "/imports/db-deprecated": { globalDb },
  "/imports/sandstorm-permissions/permissions": { SandstormPermissions, atDeadline: () => () => {},
    tokenDeadline: row => Math.min(+(row.expires || Infinity), +(row.expiresIfUnused || Infinity)) },
  "/imports/server/powerbox-webkey": { redeemPowerboxWebkey() {} },
  "/imports/server/static-asset": { StaticAssetImpl() {}, IdenticonStaticAssetImpl() {} },
  "/imports/sandstorm-identicons/helpers": { hashAppIdForIdenticon() {} },
  "/imports/server/backend": { SandstormBackend: class {} }, "/imports/server/shell-cli": { makeShellCli() {} },
  "/imports/server/gateway-router": { makeGatewayRouter() {}, rustPowerboxGrain() {}, rustGrainPowerboxContext() {},
    closeRustGrainSession() {}, async keepRustGrainSession() { if (!providerLive) throw new Error("provider ended"); } },
  "/imports/server/scheduled-job": { schedulePeriodic() {}, scheduleOneShot() {} } };
  globalThis.powerboxStub = stub;
  process.env.ROOT_URL = "http://fixture.invalid";
  const hooks = registerHooks({
    resolve(id, context, next) {
      if (stub[id]) return { url: "fixture:" + id, shortCircuit: true };
      if (id.startsWith("/imports/")) return next(path.resolve(__dirname, "../shell" + id + ".js"), context);
      return next(id, context);
    },
    load(url, context, next) {
      if (!url.startsWith("fixture:")) return next(url, context);
      const key = url.slice(8), expr = "globalThis.powerboxStub[" + JSON.stringify(key) + "]";
      return { format: "module", shortCircuit: true, source: stub[key].default ?
        "export default " + expr + ".default" : "export const {" + Object.keys(stub[key]) + "} = " + expr };
    },
  });
  t.after(() => { hooks.deregister(); delete globalThis.powerboxStub; });
  const { hashSturdyRef } = await import("../shell/imports/server/persistent.js");
  const { makeHackSessionContext } = await import("../shell/imports/server/hack-session.js");
  const { fulfillPowerboxUiView } = await import("../shell/imports/sandstorm-ui-powerbox/powerbox-server.js");
  await import("../shell/imports/server/core.js");
  await db.collection("users").insertMany([{ _id: "alice", type: "account" }, { _id: "credential", type: "credential" }]);
  await db.collection("grains").insertOne({ _id: "target", userId: "alice", title: "Target" });
  await sessions.insertOne({ _id: "session", grainId: "receiver", timestamp: Date.now(), userId: "alice", identityId: "identity" });
  await t.test("direct issuance checks the account, receiving session and both grain proofs", async () => {
    const issue = (user = "alice", receiver = "receiver") =>
      fulfillPowerboxUiView(globalDb, user, "session", "target", "label", { allAccess: null }, receiver);
    await assert.rejects(issue("credential"), { error: 403 });
    await assert.rejects(issue("alice", "other"), { error: 403 });
    graph.delete("target"); await assert.rejects(issue(), { error: 403 }); graph.add("target");
    await db.collection("users").updateOne({ _id: "alice" }, { $set: { suspended: {} } });
    await assert.rejects(issue(), { error: 403 });
    await db.collection("users").updateOne({ _id: "alice" }, { $unset: { suspended: 1 } });
    assert.equal(await tokens.countDocuments(), 0);
    const result = await issue();
    const row = await tokens.findOne({ _id: hashSturdyRef(result.sturdyRef) });
    assert.deepEqual(row.owner, { clientPowerboxRequest: { sessionId: "session", grainId: "receiver" } });
  });
  await t.test("interrupted staged offers leave no user grant; successful offers retain their restrictions", async () => {
    const context = makeHackSessionContext("receiver", "session", "alice", "");
    const cap = { castAs: () => ({ close() {}, async save(owner) {
      const key = randomUUID();
      await tokens.insertOne({ _id: hashSturdyRef(key), owner, grainId: "target", created: new Date(),
        accountId: "alice", roleAssignment: { allAccess: null } });
      return { sturdyRef: Buffer.from(key) };
    } }) };
    const offer = bits => context.offer(cap, bits, { tags: [{ id: "view", value: Buffer.from("tag") }] });
    rejectPublication = true;
    await assert.rejects(offer([]), { error: 403 });
    rejectPublication = false;
    assert.equal(await tokens.countDocuments({ "owner.clientPowerboxOffer": { $exists: true } }), 0);
    const owned = { "owner.user.accountId": "alice" };
    assert.equal(await tokens.countDocuments(owned), 0);
    await offer([true]); await offer([true]); await offer([false]);
    assert.equal(await tokens.countDocuments(owned), 2);
    const view = (await sessions.findOne({ _id: "session" })).powerboxView.offer.uiView;
    const chosen = await tokens.findOne({ _id: view.tokenId });
    assert.deepEqual(chosen.requirements, [{ permissionsHeld: { grainId: "receiver", accountId: "alice", permissions: [false] } }]);
  });
  await t.test("guest acceptance reuses only equivalent grants, including after a changed-role collision", async () => {
    const guest = "guest-session", parent = "parent";
    await sessions.insertOne({ _id: "guest", grainId: "receiver", hashedToken: hashSturdyRef(guest), timestamp: Date.now() });
    const accept = async role => {
      const key = randomUUID();
      await tokens.insertOne({ _id: hashSturdyRef(key), grainId: "target", parentToken: parent,
        roleAssignment: { roleId: role }, owner: { clientPowerboxOffer: { sessionId: "guest" } }, created: new Date() });
      return methods.acceptPowerboxOffer.call({ connection: { sandstormDb: globalDb } }, "guest", key, guest);
    };
    const first = await accept(0);
    assert.equal(await accept(0), first);
    const second = await accept(1);
    assert.notEqual(second, first);
    assert.equal(await accept(1), second);
    assert.equal(await tokens.countDocuments({ "owner.webkey": { $exists: true }, parentToken: parent }), 2);
  });
  await t.test("hosted result delivery rechecks the provider after a wait and before first acknowledgment", async () => {
    const { rustPowerbox } = await import("../shell/imports/server/rust-shell-powerbox.js");
    const api = rustPowerbox(globalDb);
    const row = { token: "receipt", descriptor: "matched" };
    const request = { parent: { accountId: "alice", sessionId: "session" }, provider: { sessionId: "provider" } };
    let notify, stopCount = 0;
    const observing = Promise.withResolvers();
    collections.sessions.find = (query) => ({ async observeAsync(callbacks) {
      assert.equal(query["powerboxRequest.requestingSession"], "session");
      notify = () => callbacks.changed({ powerboxView: { fulfill: row } });
      observing.resolve();
      return { stop() { ++stopCount; } };
    } });
    const pending = api.poll(request);
    await observing.promise;
    providerLive = false;
    notify();
    await assert.rejects(pending, /provider ended/);
    assert.equal(request.result, undefined);
    assert.equal(stopCount, 1);
    providerLive = true;
    collections.sessions.find = () => ({ async observeAsync(callbacks) {
      callbacks.added({ powerboxView: { fulfill: row } });
      return { stop() { ++stopCount; } };
    } });
    assert.equal((await api.poll(request)).token, row.token);
    assert.equal((await api.poll(request)).token, row.token);
    await assert.rejects(api.acknowledge(request, { deliveredToken: "wrong" }), /Unknown delivery/);
    providerLive = false;
    await assert.rejects(api.acknowledge(request, { deliveredToken: row.token }), /provider ended/);
    assert.ok(!request.delivered);
    providerLive = true;
    await api.acknowledge(request, { deliveredToken: row.token });
    providerLive = false;
    await api.acknowledge(request, { deliveredToken: row.token });
    assert.equal(stopCount, 2);
  });
  await t.test("driver failure and a changed grant preserve first use; success spends it after dispatch", async () => {
    const key = randomUUID(), _id = hashSturdyRef(key), deadline = new Date(Date.now() + 60000);
    await tokens.insertOne({ _id, owner: { frontend: null }, frontendRef: { fixture: "first" }, expiresIfUnused: deadline });
    const restore = () => globalThis.restoreInternal(globalDb, key, { frontend: null });
    registry.restore = async () => { throw new Error("driver unavailable"); };
    await assert.rejects(restore(), /driver unavailable/);
    assert.deepEqual((await tokens.findOne({ _id })).expiresIfUnused, deadline);
    let closed = false;
    registry.restore = async () => {
      await tokens.updateOne({ _id }, { $set: { frontendRef: { fixture: "new" } } });
      return { close() { closed = true; } };
    };
    await assert.rejects(restore(), /changed/);
    assert.ok(closed);
    assert.deepEqual((await tokens.findOne({ _id })).expiresIfUnused, deadline);
    await restore();
    assert.equal((await tokens.findOne({ _id })).expiresIfUnused, undefined);
  });
  await t.test("restored app objects keep observed authority on derived saves and revoke live handles", async () => {
    const key = randomUUID(), _id = hashSturdyRef(key);
    await tokens.insertOne({ _id, owner: { grain: { grainId: "receiver" } }, grainId: "provider",
      objectId: { appRef: Buffer.from("original") } });
    let persistence, released = false;
    globalThis.globalBackend.useGrain = (_grain, use) => use({ restore: async (_ref, _obsolete, _parent, save) => {
      persistence = save;
      return { persistsClaimDescendants: true, cap: { close() {}, castAs: () => ({ close() {},
        async addRequirements(reqs, observer) {
          assert.deepEqual(reqs, [{ tokenValid: _id }]);
          observer.dropWhenRevoked({ close() { released = true; } });
          return { cap: { close() {} } };
        } }) } };
    } });
    const owner = { grain: { grainId: "receiver" } };
    await globalThis.restoreInternal(globalDb, key, owner);
    const saved = await persistence.saveDerived(Buffer.from("other"), owner, []);
    const row = await tokens.findOne({ _id: hashSturdyRef(saved.token) }, { promoteBuffers: true });
    assert.deepEqual(row.objectId.appRef, Buffer.from("other"));
    assert.deepEqual(row.requirements, [{ tokenValid: _id }]);
    invalidate();
    assert.ok(released);
    assert.ok(stopped > 0);
    await assert.rejects(persistence.save(owner, []), { error: 403 });
  });
});
