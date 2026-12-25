import assert from "node:assert/strict";
import { Mongo } from "meteor/mongo";
import { SandstormDb, setAppIndexHttpCallForTests } from "/imports/sandstorm-db/db";
import Capnp from "/imports/server/capnp";
import { publishPowerboxOptions } from "/imports/sandstorm-ui-powerbox/powerbox-server";
import {
  cacheProviderView, discoverApps, matchesProvision, provisionTagIds, refreshProvider,
} from "/imports/sandstorm-ui-powerbox/discovery";

const { PowerboxDescriptor } = Capnp.importSystem("sandstorm/powerbox.capnp");
const source = "https://index.example.org";
const packageId = "b5bb9d8014a0f9b1d61e21e796d78dcc";
const tag = { id: "10986060915021696495" };
const other = { id: "10986060915021696496" };
const query = { tags: [tag] };
function advertise(tags, quality = "acceptable") {
  const descriptor = Capnp.serializePacked(PowerboxDescriptor, { tags, quality }).toString("base64");
  return { descriptor, description: { defaultText: "View Word documents" } };
}

describe("local Powerbox app discovery", function () {
  let db;
  let collections;
  async function list(...queries) {
    return discoverApps(db, "user", queries);
  }

  beforeEach(async function () {
    collections = {};
    for (const name of ["users", "grains", "packages", "settings", "appIndex", "userActions"]) {
      collections[name] = new Mongo.Collection(null);
    }

    db = {
      collections,
      isAccountSignedUpAsync: async user => !!user,
      userApiTokens: () => collections.users.find({ _id: "none" }),
      getAllPreinstalledAppIds: async () => [],
    };
    await collections.users.insertAsync({ _id: "user" });
    await collections.settings.insertAsync({ _id: "appUpdatesEnabled", value: true });
    await collections.settings.insertAsync({ _id: "appIndexUrl", value: source });
    await collections.appIndex.insertAsync({
      _id: "viewer", name: "Viewer", packageId, powerboxSource: source,
      powerboxTagIds: [tag.id, other.id],
      powerboxProvides: [{ descriptor: "AA==" }, advertise([tag]), advertise([other])],
    });
  });

  it("offers the configured package URL once per app and ignores invalid or legacy data", async function () {
    await collections.appIndex.insertAsync({ _id: "legacy", packageId, name: "Legacy" });
    assert.deepEqual(await list(query, { tags: [other] }), [{
      appId: "viewer", name: "Viewer", description: "View Word documents", packageId,
      packageUrl: source + "/packages/" + packageId,
    }]);
    assert.deepEqual(await list({ tags: [tag, other] }), []);
    assert.deepEqual(await list({ tags: [] }), []);
    assert.deepEqual(await list(query, { ...query, quality: "unacceptable" }), []);
  });

  it("skips unacceptable provisions for both live grains and suggestions", async function () {
    assert.equal(matchesProvision(query, { tags: [tag], quality: "unacceptable" }), false);
    await collections.appIndex.updateAsync("viewer", {
      $set: { powerboxProvides: [advertise([tag], "unacceptable")] },
    });
    assert.deepEqual(await list(query), []);
  });

  it("refreshes and retires suggestions with the ordinary index download", async function () {
    const downloads = [];
    let apps = [{
      appId: "new", name: "New", packageId, versionNumber: 1,
      powerboxProvides: [advertise([tag])],
    }];
    setAppIndexHttpCallForTests(async (method, url) => {
      downloads.push([method, url]);
      return { data: { apps } };
    });
    try {
      await SandstormDb.prototype.updateAppIndex.call(db);
      assert.deepEqual((await collections.appIndex.findOneAsync("new")).powerboxTagIds, [tag.id]);
      assert.deepEqual((await list(query)).map(app => app.appId), ["new"]);
      assert.deepEqual(downloads, [["GET", source + "/apps/index.json"]]);
      apps = [];
      await SandstormDb.prototype.updateAppIndex.call(db);
      assert.deepEqual(await list(query), []);
      assert.ok(await collections.appIndex.findOneAsync("new"));
    } finally {
      setAppIndexHttpCallForTests(undefined);
    }
  });

  it("matches structured tag values with the native Powerbox matcher", async function () {
    const valued = tags => ({ ...tag, value: Capnp.serialize(PowerboxDescriptor, { tags }) });
    await collections.appIndex.updateAsync("viewer", { $set: {
      powerboxProvides: [advertise([valued([tag])])],
    } });
    assert.equal((await list(query)).length, 1);
    assert.equal((await list({ tags: [valued([tag])] })).length, 1);
    assert.deepEqual(await list({ tags: [valued([other])] }), []);
  });

  it("uses only the current user's installed version even when updates are off", async function () {
    await collections.userActions.insertAsync({ userId: "someone", appId: "viewer", packageId });
    assert.ok((await list(query))[0].packageUrl);
    await collections.userActions.insertAsync({ userId: "user", appId: "viewer", packageId });
    assert.deepEqual(await list(query), []);
    await collections.settings.updateAsync("appUpdatesEnabled", { $set: { value: false } });
    await collections.packages.insertAsync({
      _id: packageId, appId: "viewer", manifest: {
        appTitle: { defaultText: "Installed" }, metadata: { powerboxProvides: [advertise([tag])] },
      },
    });
    const [app] = await list(query);
    assert.equal(app.packageId, packageId);
    assert.equal(app.packageUrl, null);
  });

  it("uses the new grain's actual view and releases the view capability", async function () {
    await collections.grains.insertAsync({ _id: "grain" });
    let closed = 0;
    const view = {
      async getViewInfo() {
        return { appTitle: {}, grainIcon: {}, matchRequests: [{ tags: [other] }] };
      },
      close() { closed++; },
    };
    const supervisor = { getMainView: () => ({ view }), close() {} };
    await cacheProviderView(db, "grain", { supervisor });
    const grain = await collections.grains.findOneAsync("grain");
    assert.deepEqual(grain.cachedViewInfo, { matchRequests: [{ tags: [other] }] });
    assert.equal(closed, 1);

    await collections.grains.insertAsync({ _id: "needs-setup" });
    view.getViewInfo = async () => { throw new Error("not ready"); };
    await assert.rejects(cacheProviderView(db, "needs-setup", { supervisor }), /not ready/);
    assert.equal((await collections.grains.findOneAsync("needs-setup")).cachedViewInfo, undefined);
    assert.equal(closed, 2);
  });

  function published(...descriptors) {
    const results = [];
    return new Promise((resolve, reject) => {
      publishPowerboxOptions.call({
        userId: "user",
        connection: { sandstormDb: db, frontendRefRegistry: { query: async () => [] } },
        added(collection, id, fields) { results.push(fields); },
        ready() { resolve(results); },
        error: reject,
      }, "request", descriptors.map(d => advertise(d.tags, d.quality).descriptor));
    });
  }

  it("matches individual capabilities consistently in either query order", async function () {
    const exclude = { tags: [tag, other], quality: "unacceptable" };
    const both = { tags: [tag, other] };
    const entries = [advertise(both.tags), advertise([tag])];
    await collections.grains.insertAsync({
      _id: "grain", userId: "user", cachedViewInfo: { matchRequests: [both, query] },
    });
    await collections.appIndex.updateAsync("viewer", { $set: { powerboxProvides: entries } });
    for (const order of [[exclude, query], [query, exclude]]) {
      const results = await published(...order);
      assert.equal(results.length, 2);
      assert.ok(results.some(r => r.hostedObject));
      assert.ok(results.some(r => r.suggestion));
    }

    await collections.grains.updateAsync("grain", { $set: { "cachedViewInfo.matchRequests": [both] } });
    await collections.appIndex.updateAsync("viewer", { $set: { powerboxProvides: entries.slice(0, 1) } });
    assert.deepEqual(await published(query, exclude), []);
    assert.deepEqual(await published(exclude, query), []);
  });

  it("keeps a live provider available when the app index fails", async function () {
    await collections.grains.insertAsync({
      _id: "grain", userId: "user", cachedViewInfo: { matchRequests: [query] },
    });
    await collections.userActions.insertAsync({ userId: "user", appId: "viewer", packageId });
    await collections.packages.insertAsync({
      _id: packageId, appId: "viewer", manifest: {
        appTitle: { defaultText: "Installed" }, metadata: { powerboxProvides: [advertise([tag])] },
      },
    });
    collections.appIndex.find = () => { throw new Error("index offline"); };
    const results = await published(query);
    assert.ok(results.some(r => r.grainId === "grain"));
    assert.ok(results.some(r => r.suggestion?.name === "Installed"));
    collections.packages.find = () => { throw new Error("package lookup failed"); };
    assert.deepEqual((await published(query)).map(r => r.grainId), ["grain"]);
  });

  it("indexes valid positive provisions and skips unrelated apps", async function () {
    assert.deepEqual(provisionTagIds([{}, advertise([tag]), advertise([tag]),
        advertise([other], "unacceptable")]), [tag.id]);
    await collections.appIndex.updateAsync("viewer", { $set: { powerboxTagIds: [other.id] } });
    assert.deepEqual(await list(query), []);
  });

  it("refreshes a newly configured grain before rerunning the request", async function () {
    await collections.grains.insertAsync({ _id: "grain", userId: "user" });
    let ready = false;
    const backend = {
      async continueGrain() {
        return { supervisor: {
          getMainView: () => ({ view: {
            getViewInfo: async () => ({ matchRequests: ready ? [query] : [] }),
            close() {},
          } }),
          close() {},
        } };
      },
    };
    await cacheProviderView(db, "grain", backend.continueGrain());
    assert.ok(!(await published(query)).some(r => r.hostedObject));
    ready = true;
    assert.equal(await refreshProvider(db, backend, "user", "grain"), true);
    assert.ok((await published(query)).some(r => r.grainId === "grain" && r.hostedObject));
  });

  it("bounds startup and view reads and ignores late replies", async function () {
    await collections.grains.insertAsync({ _id: "grain" });
    let closed = 0;
    let finish;
    const pending = new Promise(resolve => { finish = resolve; });
    const supervisor = {
      getMainView: () => ({ view: { getViewInfo: () => pending, close() { closed++; } } }),
      close() { closed++; },
    };
    await assert.rejects(cacheProviderView(db, "grain", { supervisor }, 5), /timed out/);
    assert.equal(closed, 2);
    await assert.rejects(cacheProviderView(db, "grain", pending, 5), /timed out/);
    finish({ supervisor });
    await pending;
    assert.equal(closed, 3);
    assert.equal((await collections.grains.findOneAsync("grain")).cachedViewInfo, undefined);
  });

  it("skips disabled or replaced sources and unsigned accounts", async function () {
    await collections.settings.updateAsync("appIndexUrl", { $set: { value: source + "/new" } });
    assert.deepEqual(await list(query), []);
    await collections.settings.updateAsync("appIndexUrl", { $set: { value: source } });
    await collections.settings.updateAsync("appUpdatesEnabled", { $set: { value: false } });
    assert.deepEqual(await list(query), []);
    await collections.settings.updateAsync("appUpdatesEnabled", { $set: { value: true } });
    await collections.users.removeAsync("user");
    assert.deepEqual(await list(query), []);
  });
});
