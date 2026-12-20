import fs from "fs";
import assert from "node:assert/strict";
import { Meteor } from "meteor/meteor";
import { Mongo } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";

describe("grain upgrades", function () {
  const originalUserId = Meteor.userId;
  let db, grains, upgrade, stopped;
  beforeEach(async function () {
    Meteor.userId = () => "owner";
    db = new SandstormDb();
    db.collections.devPackages = new Mongo.Collection(null);
    db.collections.packages = new Mongo.Collection(null);
    db.collections.grains = grains = new Mongo.Collection(null);
    await db.collections.packages.insertAsync({
      _id: "new", appId: "app", status: "ready",
      manifest: { minUpgradableAppVersion: 3, appVersion: 5 },
    });
    for (let i = 1; i <= 6; i++) {
      await grains.insertAsync({
        _id: "v" + i, appId: "app", userId: "owner", appVersion: i, packageId: "old",
      });
    }
    stopped = [];
    upgrade = (shutdownGrain = async id => stopped.push(id)) =>
        db.upgradeGrains("app", 5, "new", { shutdownGrain });
  });
  afterEach(function () { Meteor.userId = originalUserId; });

  it("upgrades older grains and same-version rebuilds without downgrading newer grains", async function () {
    await upgrade();
    const updated = await grains.find({ packageId: "new" }).fetchAsync();
    const expected = ["v1", "v2", "v3", "v4", "v5"];
    assert.deepEqual(updated.map(g => g._id).sort(), expected);
    assert.deepEqual(stopped.sort(), expected);
    await upgrade();
    assert.equal(stopped.length, expected.length);
  });

  it("allows successive upgrades without opening the intermediate release", async function () {
    await db.collections.packages.insertAsync({
      _id: "middle", appId: "app", status: "ready", manifest: { appVersion: 3 },
    });
    await db.upgradeGrains("app", 3, "middle", { async shutdownGrain() {} });
    assert.equal((await grains.findOneAsync("v1")).packageId, "middle");
    await upgrade();
    assert.equal((await grains.findOneAsync("v1")).packageId, "new");
    assert.deepEqual(stopped.sort(), ["v1", "v2", "v3", "v4", "v5"]);
  });

  it("preserves the original package when shutdown fails", async function () {
    await assert.rejects(upgrade(async () => { throw new Error("stop failed"); }), /stop failed/);
    assert.equal(await grains.find({ packageId: "old" }).countAsync(), 6);
  });

  it("checks the installed manifest before shutting down any grains", async function () {
    await db.collections.packages.updateAsync("new", { $set: { "manifest.appVersion": 4 } });
    await assert.rejects(upgrade(), { error: 400 });
    await db.collections.packages.removeAsync("new");
    await assert.rejects(upgrade(), { error: 400 });
    assert.deepEqual(stopped, []);
  });

  it("keeps temporary development mounts out of permanent package upgrades", async function () {
    await db.collections.devPackages.insertAsync({
      _id: "dev", appId: "app", manifest: { appVersion: 4 },
    });
    await assert.rejects(db.upgradeGrains("app", 4, "dev", {
      async shutdownGrain(id) { stopped.push(id); },
    }), { error: 400 });
    assert.deepEqual(stopped, []);
    assert.equal((await grains.findOneAsync("v4")).packageId, "old");
  });

  if (process.env.SANDSTORM_LEAN_LIFECYCLE) {
    it("matches Lean on version boundaries and rebuilding the same version", async function () {
      this.timeout(30000);
      const { versions } = JSON.parse(fs.readFileSync(process.env.SANDSTORM_LEAN_LIFECYCLE, "utf8"));
      for (const version of new Set(versions.map(row => row.version))) {
        const cases = versions.filter(row => row.version === version);
        await db.collections.packages.updateAsync("new", { $set: { manifest: { appVersion: version } } });
        await grains.removeAsync({});
        for (const { source } of cases) {
          await grains.insertAsync({
            _id: "old" + source, appId: "app", userId: "owner", appVersion: source, packageId: "old",
          });
        }
        stopped = [];
        const backend = { async shutdownGrain(id) { stopped.push(id); } };
        await db.upgradeGrains("app", version, "new", backend);
        for (const row of cases) {
          const { source } = row;
          const label = JSON.stringify(row);
          assert.equal(stopped.includes("old" + source), row.upgrade, label);
          const updated = await grains.findOneAsync("old" + source);
          assert.equal(updated.packageId, row.upgrade ? "new" : "old", label);
          assert.equal(updated.appVersion, row.upgrade ? version : source, label);
        }

        stopped = [];
        await db.upgradeGrains("app", version, "new", backend);
        for (const row of cases) {
          assert.equal(stopped.includes("old" + row.source), row.retry, JSON.stringify(row));
        }
      }

      console.log("Lean checked %d upgrade cases", versions.length);
    });
  }

  it("waits for shutdown before committing a package change", async function () {
    const stop = Promise.withResolvers();
    const entered = Promise.withResolvers();
    const result = upgrade(async () => { entered.resolve(); await stop.promise; });
    await entered.promise;
    await new Promise(resolve => setImmediate(resolve));
    const before = await grains.findOneAsync("v4");
    stop.resolve();
    await result;
    assert.equal(before.packageId, "old");
    assert.equal((await grains.findOneAsync("v4")).packageId, "new");
  });

  it("does not overwrite a concurrent package change or upgrade a newly created grain", async function () {
    await upgrade(async id => {
      if (id === "v4") {
        await grains.updateAsync(id, { $set: { packageId: "elsewhere" } });
        await grains.insertAsync({ _id: "late", appId: "app", userId: "owner",
          appVersion: 3, packageId: "old" });
      }
    });
    assert.equal((await grains.findOneAsync("v4")).packageId, "elsewhere");
    assert.equal((await grains.findOneAsync("late")).packageId, "old");
  });
});
