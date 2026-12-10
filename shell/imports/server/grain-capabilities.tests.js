import assert from "node:assert/strict";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { SandstormPermissions } from "/imports/sandstorm-permissions/permissions";
import { FrontendRefRegistry } from "/imports/server/frontend-ref";
import { listAdvertisedApis } from "/imports/server/grain-capabilities";
import Capnp from "/imports/server/capnp";
import { dropGrainCapabilityAndRestart } from "/imports/server/saved-capabilities";
import { Mongo } from "meteor/mongo";

describe("dropping a saved grain capability", function () {
  let tokens;
  let drop;
  let backend;
  let calls;

  beforeEach(async function () {
    const grains = new Mongo.Collection(null);
    tokens = new Mongo.Collection(null);
    const db = {
      collections: { grains, apiTokens: tokens },
      removeApiTokens: query => tokens.removeAsync(query),
    };
    calls = [];
    backend = {
      async shutdownGrain(grainId, userId, keepSessions) {
        calls.push(["shutdown", grainId, userId, keepSessions]);
        assert.equal(await tokens.findOneAsync("first"), undefined);
      },
      async continueGrain(grainId) {
        calls.push(["start", grainId]);
        return { supervisor: { close() {} } };
      },
    };
    drop = (userId, grainId, tokenId) =>
      dropGrainCapabilityAndRestart.call({ userId, connection: { sandstormDb: db, sandstormBackend: backend } }, grainId, tokenId);

    await grains.insertAsync({ _id: "recipient", userId: "owner" });
    const ref = { grainId: "provider", objectId: { appRef: Buffer.from([1]) } };
    for (const id of ["first", "second"]) {
      await tokens.insertAsync({ ...ref, _id: id, owner: { grain: { grainId: "recipient" } } });
    }
  });

  it("drops just the selected reference to an app object and permits a retry", async function () {
    await drop("owner", "recipient", "first");
    await drop("owner", "recipient", "first");
    assert.equal(await tokens.findOneAsync("first"), undefined);
    assert.ok(await tokens.findOneAsync("second"));
    assert.deepEqual(calls, [["shutdown", "recipient", "owner", true], ["start", "recipient"]]);
  });

  it("requires ownership of the grain and a token belonging to that grain", async function () {
    await assert.rejects(drop("other", "recipient", "first"), { error: 403 });
    await tokens.insertAsync({ _id: "unrelated", owner: { grain: { grainId: "other" } } });
    await drop("owner", "recipient", "unrelated");
    assert.ok(await tokens.findOneAsync("first"));
    assert.ok(await tokens.findOneAsync("unrelated"));
    assert.deepEqual(calls, []);
  });
  it("reports a restart failure after dropping the reference", async function () {
    backend.continueGrain = async () => { throw new Error("start failed"); };
    await assert.rejects(drop("owner", "recipient", "first"), { error: "grain-restart-failed" });
    assert.equal(await tokens.findOneAsync("first"), undefined);
  });
});

describe("browsing advertised APIs", function () {
  let db;
  let registry;
  beforeEach(async function () {
    db = new SandstormDb();
    for (const name of ["users", "apiTokens", "grains", "packages", "devPackages"]) {
      db.collections[name] = new Mongo.Collection(null);
    }
    await db.collections.users.insertAsync({ _id: "alice", loginCredentials: [] });
    registry = new FrontendRefRegistry();
  });

  it("resolves just the advertised tags of owned and accessible shared grains", async function () {
    const tag = { id: "123", name: "Conversation", methods: ["read() -> (text: Text)"] };
    const reachable = [{ id: "123", members: [{ fieldTypes: ["42"] }] },
      { id: "42", members: [{ fieldTypes: ["123"] }] }];
    const catalog = { tags: [tag, { id: "789", name: "Unadvertised" }],
      types: [...reachable, { id: "789", name: "Unadvertised" }] };
    await db.collections.packages.insertAsync({ _id: "pkg", manifest: { powerboxCatalog: catalog } });
    const grain = { private: true, appId: "app", packageId: "pkg", cachedViewInfoPackageVersion: "pkg", cachedViewInfo: { matchRequests: [
      { tags: [{ id: "123", value: "private payload" }, { id: "456" }] },
      { quality: "unacceptable", tags: [{ id: "789" }] },
    ] } };
    for (const [id, userId] of [["mine", "alice"], ["shared", "bob"], ["private", "bob"]]) {
      await db.collections.grains.insertAsync({ ...grain, _id: id, userId });
    }
    await db.collections.grains.insertAsync({ ...grain, _id: "trash", userId: "alice", trashed: new Date() });
    await db.collections.apiTokens.insertAsync({ _id: "parent", grainId: "shared", accountId: "bob",
      owner: { webkey: null }, roleAssignment: { allAccess: null } });
    await db.collections.apiTokens.insertAsync({ _id: "share", grainId: "shared", parentToken: "parent",
      owner: { user: { accountId: "alice", title: "Alice’s title" } }, roleAssignment: { allAccess: null } });

    const browse = () => listAdvertisedApis(db, registry, "alice");
    const { rows, definitions, typeTables } = await browse();
    assert.deepEqual(rows.map(r => r.grainId).sort(), ["mine", "shared"]);
    assert.deepEqual(definitions, [{ ...tag, typeTable: 0 }, { id: "456" }]);
    assert.deepEqual(typeTables, [reachable]);
    for (const row of rows) assert.deepEqual(row.tags, [0, 1]);

    await db.collections.apiTokens.updateAsync("parent", { $set: { revoked: true } });
    await db.collections.devPackages.insertAsync({ _id: "dev", appId: "app",
      manifest: { powerboxCatalog: { tags: [{ ...tag, name: "DevConversation" }] } } });
    assert.deepEqual((await browse()).rows, []);
    await db.collections.grains.updateAsync("mine", { $set: { cachedViewInfoPackageVersion: "dev" } });
    assert.deepEqual(await browse(), {
      rows: [{ grainId: "mine", tags: [0, 1] }],
      definitions: [{ ...tag, name: "DevConversation" }, { id: "456" }],
      typeTables: [],
    });
  });

  it("sends shared dependencies once per package version and keeps them out of package summaries", async function () {
    const tags = [{ id: "100", valueTypeId: "42" }, { id: "200" }];
    for (const version of ["v1", "v2"]) {
      const types = [
        { id: "100" }, { id: "200", members: [{ fieldTypes: ["42"] }] },
        { id: "42", name: version, members: [{ fieldTypes: ["42"] }] }, { id: "999" },
      ];
      await db.collections.packages.insertAsync({ _id: version, manifest: { powerboxCatalog: { tags, types } } });
      await db.collections.grains.insertAsync({ _id: version, appId: "app", packageId: version,
        userId: "alice", cachedViewInfoPackageVersion: version, cachedViewInfo: { matchRequests: [{ tags: [{ id: "100" }, { id: "200" }] }] } });
      const summary = await db.getPackageSummary(version);
      assert.deepEqual(summary.manifest.powerboxCatalog, { tags });
    }

    const { rows, definitions, typeTables } = await listAdvertisedApis(db, registry, "alice");
    assert.equal(typeTables.length, 2);
    for (const row of rows) {
      const [first, second] = row.tags.map(i => definitions[i]);
      assert.equal(first.typeTable, second.typeTable);
      const types = typeTables[first.typeTable];
      assert.deepEqual(types.map(type => type.id).sort(), ["100", "200", "42"]);
      assert.equal(types.find(type => type.id === "42").name, row.grainId);
    }
  });

  it("pairs offers only with the installed package or dev revision that produced them", async function () {
    const manifest = { powerboxCatalog: { tags: [{ id: "100", name: "Example" }] } };
    await db.collections.packages.insertAsync({ _id: "updated", manifest });
    await db.collections.grains.insertAsync({ _id: "mine", appId: "app", userId: "alice", packageId: "updated",
      cachedViewInfoPackageVersion: "previous", cachedViewInfo: { matchRequests: [{ tags: [{ id: "100" }] }] } });
    const browse = () => listAdvertisedApis(db, registry, "alice");
    const observe = version => db.collections.grains.updateAsync("mine", { $set: { cachedViewInfoPackageVersion: version } });
    assert.deepEqual((await browse()).rows, []);
    await observe(null);
    assert.deepEqual((await browse()).definitions, [{ id: "100" }]);
    await observe("updated");
    assert.deepEqual((await browse()).definitions, manifest.powerboxCatalog.tags);

    await db.collections.devPackages.insertAsync({ _id: "mount", appId: "app", devRevision: 2, manifest });
    await observe("mount:1");
    assert.deepEqual((await browse()).rows, []);
    await observe("mount:2");
    assert.deepEqual((await browse()).definitions, manifest.powerboxCatalog.tags);
    await db.collections.devPackages.removeAsync("mount");
    assert.deepEqual((await browse()).rows, []);
  });

  it("keeps decoded ApiSession values on the owner's offer and preserves tag order", async function () {
    const api = Capnp.importSystem("sandstorm/api-session.capnp").ApiSession;
    const details = { canonicalUrl: "https://example.org/api", authentication: "basic", oauthScopes: ["read"] };
    const value = Capnp.serialize(api.PowerboxTag, { ...details, oauthScopes: [{ name: "read" }] });
    const offer = { quality: "preferred", tags: [{ id: "456" }, { id: api.typeId, value }] };
    for (const [id, owner] of [["mine", "alice"], ["shared", "bob"]]) {
      await db.collections.grains.insertAsync({ _id: id, userId: owner, private: true,
        appId: "app", packageId: "pkg", cachedViewInfo: { matchRequests: [offer] } });
    }
    await db.collections.apiTokens.insertAsync({ _id: "share", grainId: "shared", accountId: "bob",
      owner: { user: { accountId: "alice", title: "Shared" } }, roleAssignment: { allAccess: null } });
    const { rows, definitions } = await listAdvertisedApis(db, registry, "alice");
    assert.deepEqual(rows.find(row => row.grainId === "mine"),
        { grainId: "mine", tags: [0, 1], preferred: true, details: [null, details] });
    assert.deepEqual(rows.find(row => row.grainId === "shared"),
        { grainId: "shared", tags: [0, 1], preferred: true });
    assert.deepEqual(definitions.map(tag => tag.id), ["456", api.typeId]);
  });

  it("checks empty shares only until one accessible grain establishes UiView eligibility", async function () {
    registry.register({ typeId: "1", availableForDiscovery: (_db, _account, hasGrains) => hasGrains });
    for (const id of ["a", "b", "c"]) {
      await db.collections.grains.insertAsync({ _id: id, userId: "bob", private: true });
      await db.collections.apiTokens.insertAsync({ _id: id, grainId: id, owner: { user: { accountId: "alice" } } });
    }
    const original = SandstormPermissions.mayOpenGrainAsync;
    const checked = [];
    try {
      SandstormPermissions.mayOpenGrainAsync = async (_db, vertex) => {
        checked.push(vertex.grain._id);
        return checked.length === 2;
      };
      const browse = () => listAdvertisedApis(db, registry, "alice");
      assert.deepEqual((await browse()).rows, [{ tags: [0] }]);
      assert.equal(checked.length, 2);
      await db.collections.grains.insertAsync({ _id: "mine", userId: "alice" });
      checked.length = 0;
      assert.deepEqual((await browse()).rows, [{ tags: [0] }]);
      assert.deepEqual(checked, []);
      await db.collections.grains.updateAsync("c", { $set: { cachedViewInfo: { matchRequests: [{ tags: [] }] } } });
      assert.deepEqual((await browse()).rows, [{ tags: [0] }]);
      assert.deepEqual(checked, ["c"]);
    } finally {
      SandstormPermissions.mayOpenGrainAsync = original;
    }
  });

  it("shows schema details only for eligible shell handlers and omits their picker options", async function () {
    const api = Capnp.importSystem("sandstorm/api-session.capnp").ApiSession;
    const query = () => assert.fail("discovery must not query picker options");
    registry.register({ typeId: api.typeId, query, availableForDiscovery: (_db, account) => account._id === "alice" });
    registry.register({ typeId: "100", query });
    registry.register({ typeId: "101", availableForDiscovery: (_db, _id, hasGrains) => hasGrains,
      query: () => assert.fail("unnecessary picker lookup") });
    registry.register({ frontendRefField: "restoreOnly" });

    await assert.rejects(listAdvertisedApis(db, registry, null), { error: 403 });
    const { rows, definitions, typeTables } = await listAdvertisedApis(db, registry, "alice");
    assert.deepEqual(rows, [{ tags: [0] }]);
    const [apiTag] = definitions;
    assert.equal(apiTag.id, api.typeId);
    assert.equal(apiTag.name, "ApiSession");
    assert.ok(apiTag.methods.some(method => method.startsWith("get(")));
    assert.ok(apiTag.fields.includes("canonicalUrl: Text"));
    const types = typeTables[apiTag.typeTable];
    assert.ok(types.some(type => type.id === apiTag.valueTypeId));
    assert.ok(types.some(type => type.name === "Context"));
    assert.ok(!types.some(type => type.name === "IpNetwork"));
  });
});
