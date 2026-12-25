import assert from "node:assert/strict";
import { Mongo } from "meteor/mongo";
import { SandstormDb, setAppIndexHttpCallForTests } from "/imports/sandstorm-db/db";
import Capnp from "/imports/server/capnp";
import { discoverApps } from "/imports/sandstorm-ui-powerbox/discovery";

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
    for (const name of ["users", "packages", "settings", "appIndex", "userActions"]) {
      collections[name] = new Mongo.Collection(null);
    }

    db = {
      collections,
      isAccountSignedUpAsync: async user => !!user,
      getAllPreinstalledAppIds: async () => [],
    };
    await collections.users.insertAsync({ _id: "user" });
    await collections.settings.insertAsync({ _id: "appUpdatesEnabled", value: true });
    await collections.settings.insertAsync({ _id: "appIndexUrl", value: source });
    await collections.appIndex.insertAsync({
      _id: "viewer", name: "Viewer", packageId, powerboxSource: source,
      powerboxProvides: [{ descriptor: "AA==" }, advertise([tag]), advertise([other])],
    });
  });

  it("offers a local install link once per app and ignores invalid or legacy data", async function () {
    await collections.appIndex.insertAsync({ _id: "legacy", packageId, name: "Legacy" });
    assert.deepEqual(await list(query, { tags: [other] }), [{
      appId: "viewer", name: "Viewer", description: "View Word documents", install: true,
      href: "/install/" + packageId + "?url=" + encodeURIComponent(source + "/packages/" + packageId),
    }]);
    assert.deepEqual(await list({ tags: [tag, other] }), []);
    assert.deepEqual(await list({ tags: [] }), []);
    assert.deepEqual(await list(query, { ...query, quality: "unacceptable" }), []);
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
    assert.equal((await list(query))[0].install, true);
    await collections.userActions.insertAsync({ userId: "user", appId: "viewer", packageId });
    assert.deepEqual(await list(query), []);
    await collections.settings.updateAsync("appUpdatesEnabled", { $set: { value: false } });
    await collections.packages.insertAsync({
      _id: packageId, appId: "viewer", manifest: {
        appTitle: { defaultText: "Installed" }, metadata: { powerboxProvides: [advertise([tag])] },
      },
    });
    const [app] = await list(query);
    assert.equal(app.href, "/apps/viewer");
    assert.equal(app.install, false);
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
