// Run with node --test tests/credential-transactions.test.cjs after building the native bundle.
// Load the production Meteor method bodies and Mongo driver against a private replica set.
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
const { pathToFileURL } = require("node:url");

const root = path.resolve(__dirname, "..");
const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || path.join(root, "build/dev");
const { MongoClient } = require(path.join(build,
    "shell-build/bundle/programs/server/npm/node_modules/meteor/npm-mongo/node_modules/mongodb"));

test("Meteor credential transactions and native-compatible Mongo guards", async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "credential-tx-"));
  const listener = net.createServer().listen(0, "127.0.0.1");
  await once(listener, "listening");
  const host = "127.0.0.1:" + listener.address().port;
  const port = listener.address().port;
  await new Promise(resolve => listener.close(resolve));
  const mongo = spawn(path.join(build, "bundle/bin/mongod7"), ["--dbpath", dir,
    "--replSet", "fixture", "--port", String(port), "--bind_ip", "127.0.0.1",
    "--nounixsocket", "--wiredTigerCacheSizeGB", "0.25"], { stdio: "ignore" });
  const client = new MongoClient("mongodb://" + host + "/?directConnection=true");
  t.after(async () => {
    await client.close();
    const exited = once(mongo, "exit");
    mongo.kill();
    await exited;
    await fs.rm(dir, { recursive: true, force: true });
  });
  const admin = client.db("admin");
  assert.equal((await admin.command({ serverStatus: 1 })).pid, mongo.pid);
  await admin.command({ replSetInitiate: { _id: "fixture", members: [{ _id: 0, host }] } });
  while (!(await admin.command({ hello: 1 })).isWritablePrimary) {
    await new Promise(resolve => setTimeout(resolve, 30));
  }
  const db = client.db("fixture");
  const users = db.collection("users");
  await users.createIndex({ "loginCredentials.id": 1 }, { sparse: true, unique: true });

  const methods = {};
  const Meteor = { settings: { public: { allowUninvited: true } },
    Error: class extends Error { constructor(code, reason) { super(reason); this.error = code; } },
    methods: obj => Object.assign(methods, obj), publish() {}, users: { rawCollection: () => users } };
  const Accounts = { _validateNewUserHooks: [], _onCreateUserHook: (o, user) => ({ ...user, profile: o.profile }),
    _generateStampedLoginToken: () => ({ token: randomUUID(), when: new Date() }),
    _hashStampedToken: stamp => ({ hashedToken: stamp.token, when: stamp.when }),
    _loginMethod: async (_invocation, _name, _args, _type, publish) => publish() };
  class SandstormDb { static async fillInProfileDefaultsAsync() {} }
  class SandstormBackend {}
  const stubs = { "meteor/meteor": { Meteor }, "meteor/random": { Random: { id: randomUUID } },
    "meteor/accounts-base": { Accounts }, "meteor/check": { check() {} },
    "meteor/mongo": { MongoInternals: { defaultRemoteCollectionDriver: () => ({ mongo: { db, client } }) } },
    "/imports/shared/collection-utils": { pick() {} }, "/imports/sandstorm-db/db": { SandstormDb },
    "/imports/server/backend": { SandstormBackend } };
  globalThis.credentialTestModules = stubs;
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (stubs[specifier]) return { url: "fixture:" + specifier, shortCircuit: true };
      if (specifier.endsWith("credential-transactions")) return next(specifier + ".js", context);
      return next(specifier, context);
    },
    load(url, context, next) {
      if (!url.startsWith("fixture:")) return next(url, context);
      const key = url.slice(8);
      return { format: "module", shortCircuit: true, source: "export const {" +
          Object.keys(stubs[key]).join(",") + "} = globalThis.credentialTestModules[" + JSON.stringify(key) + "];" };
    },
  });
  t.after(() => { hooks.deregister(); delete globalThis.credentialTestModules; });
  const server = path.join(root, "shell/imports/server");
  await import(pathToFileURL(path.join(server, "accounts/credentials/credentials-server.js")));
  const { publishOwnedGrain } = await import(pathToFileURL(path.join(server, "grain-publication.js")));
  const credential = id => ({ _id: id, type: "credential", profile: {}, services: { dev: { name: id } } });
  const account = (id, login) => ({ _id: id, type: "account",
    loginCredentials: login ? [{ id: login }] : [], nonloginCredentials: [] });
  const link = (id, target, login = true) =>
    Accounts.linkCredentialToAccount(new SandstormDb(), new SandstormBackend(), id, target, login);
  const call = (method, userId, ...args) => methods[method].call({ userId }, ...args);

  await t.test("concurrent first login converges, and transfer honors the unique login index", async () => {
    await users.insertMany([credential("first"), credential("primary"), account("target", "primary")]);
    const [owner, second] = await Promise.all([1, 2].map(() => call("createAccountForCredential", "first")));
    assert.equal(owner, second);
    await link("first", "target");
    assert.equal(await users.findOne({ _id: owner }), null);
    assert.equal((await users.findOne({ "loginCredentials.id": "first" }))._id, "target");
    await call("loginWithCredential", "first", "target");
    assert.equal((await users.findOne({ _id: "target" })).services.resume.loginTokens.length, 1);
    await call("setCredentialAllowsLogin", "target", "first", false);
    await assert.rejects(call("loginWithCredential", "first", "target"), /unavailable/);
    await assert.rejects(call("unlinkCredential", "target", "target", "primary"), /Keep at least one/);
  });

  await t.test("nonlogin sharing and native guard contention", async () => {
    await users.insertMany([credential("shared"), account("another", "another-primary")]);
    await link("shared", "target", false);
    await client.withSession(async session => {
      session.startTransaction();
      // Same BSON writer and credential revision as the native linking transaction.
      await users.updateOne({ _id: "shared" }, { $inc: { rustShellWriteRevision: 1 } }, { session });
      const promotion = call("setCredentialAllowsLogin", "target", "shared", true);
      const rejected = assert.rejects(promotion, /shared credential/);
      await users.updateOne({ _id: "another" }, { $addToSet: { nonloginCredentials: { id: "shared" } } }, { session });
      await session.commitTransaction();
      await rejected;
    });
    await assert.rejects(call("unlinkCredential", "another", "target", "shared"), /Sign in to the account/);
    await assert.rejects(call("createAccountForCredential", "shared"), /already belongs/);
  });

  await t.test("conversion requires a durable login for current and legacy demos", async () => {
    for (const legacy of [false, true]) {
      const id = legacy ? "legacy" : "modern";
      const temp = id + "-temporary";
      const demo = { ...account(id, legacy && temp), expires: new Date(Date.now() + 60000) };
      if (legacy) await users.insertOne({ ...credential(temp), expires: demo.expires, services: { demo: {} } });
      await users.insertMany([demo, credential(id + "-email")]);
      await assert.rejects(link(id + "-email", id, false), /needs a permitted login/);
      assert.deepEqual((await users.findOne({ _id: id })).loginCredentials, demo.loginCredentials);
      await link(id + "-email", id);
      const converted = await users.findOne({ _id: id });
      assert.equal(converted.expires, undefined);
      assert.deepEqual(converted.loginCredentials, [{ id: id + "-email" }]);
      if (legacy) {
        assert.deepEqual(converted.nonloginCredentials, [{ id: temp }]);
        await assert.rejects(call("setCredentialAllowsLogin", id, temp, true), /unavailable/);
      }
    }
  });

  await t.test("purge removes private credentials and preserves shared or account-shaped references", async () => {
    const { deleteClaimedAccount, deleteOrphanCredential } =
      await import(pathToFileURL(path.join(root, "shell/imports/sandstorm-db/credential-cleanup.js")));
    const donor = { ...account("purged", "private"), suspended: { purging: true },
      nonloginCredentials: [{ id: "shared" }, { id: "target" }] };
    await users.insertMany([donor, credential("private")]);
    await assert.rejects(call("loginWithCredential", "private", "purged"), /unavailable/);
    const finish = () => client.withSession(session => session.withTransaction(() =>
      deleteClaimedAccount(users, session, "purged")));
    assert.deepEqual((await Promise.all([finish(), finish()])).sort(), [false, true]);
    assert.equal(await users.findOne({ _id: "private" }), null);
    assert.equal(await users.findOne({ _id: "purged" }), null);
    assert.ok(await users.findOne({ _id: "shared" }));
    assert.ok(await users.findOne({ _id: "target" }));
    await client.withSession(session => session.withTransaction(() =>
      deleteOrphanCredential(users, session, "legacy-temporary", { expires: { $lt: new Date() } })));
    assert.ok(await users.findOne({ _id: "legacy-temporary" }));
  });

  await t.test("grain publication and account retirement have one winner", async () => {
    for (let i = 0; i < 8; ++i) {
      const id = "donor-" + i;
      const proof = "credential-" + i;
      await users.insertMany([credential(proof), account(id, proof)]);
      const results = await Promise.allSettled([link(proof, "target"),
        publishOwnedGrain({ _id: id, userId: id })]);
      assert.equal(results.filter(result => result.status === "fulfilled").length, 1);
      assert.equal(!!await users.findOne({ _id: id }), !!await db.collection("grains").findOne({ userId: id }));
    }
  });
});
