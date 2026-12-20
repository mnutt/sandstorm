import fs from "fs";
import assert from "node:assert/strict";
import { Meteor } from "meteor/meteor";
import { Mongo } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";

describe("grain deletion", function () {
  let db, owner;
  beforeEach(async function () {
    db = new SandstormDb();
    for (const name of ["grains", "apiTokens", "scheduledJobs", "deleteStats",
                        "activitySubscriptions", "packages"]) {
      db.collections[name] = new Mongo.Collection(null);
    }
    owner = await Meteor.users.insertAsync({ storageUsage: 100 });
    await db.collections.grains.insertAsync({
      _id: "g", userId: owner, size: 30, lastUsed: new Date(), appId: "app",
    });
  });
  afterEach(async function () { await Meteor.users.removeAsync(owner); });

  async function overlap(count) {
    const ready = Promise.withResolvers();
    let waiting = 0;
    const backend = {
      async deleteGrain() {
        if (++waiting === count) ready.resolve();
        await ready.promise;
      },
    };
    const remove = () => db.deleteGrains({ _id: "g" }, backend, "grain");
    const counts = await Promise.all(Array.from({ length: count }, remove));
    return counts.reduce((a, b) => a + b, 0);
  }

  it("accounts for a grain only once when two deletions overlap", async function () {
    assert.equal(await overlap(2), 1);
    assert.equal((await Meteor.users.findOneAsync(owner)).storageUsage, 70);
    assert.equal(await db.collections.deleteStats.find().countAsync(), 1);
  });

  if (process.env.SANDSTORM_LEAN_LIFECYCLE) {
    it("matches Lean when multiple callers finish deleting a grain", async function () {
      this.timeout(30000);
      const { deletions } = JSON.parse(fs.readFileSync(process.env.SANDSTORM_LEAN_LIFECYCLE, "utf8"));
      const grain = await db.collections.grains.findOneAsync("g");
      for (const row of deletions) {
        await Meteor.users.updateAsync(owner, { $set: { storageUsage: 100 } });
        await db.collections.deleteStats.removeAsync({});
        await db.collections.grains.upsertAsync("g", { ...grain, size: row.size });
        assert.equal(await overlap(row.count), row.deletions, JSON.stringify(row));
        assert.equal((await Meteor.users.findOneAsync(owner)).storageUsage, row.usage);
        assert.equal(await db.collections.deleteStats.find().countAsync(), row.deletions);
      }

      console.log("Lean checked %d overlapping deletion cases", deletions.length);
    });
  }

  it("waits for scheduled-job cleanup before reporting completion", async function () {
    await db.collections.grains.updateAsync("g", { $set: { size: 0 } });
    await db.collections.scheduledJobs.insertAsync({ grainId: "g" });
    const entered = Promise.withResolvers();
    const finish = Promise.withResolvers();
    db.deleteScheduledJob = async () => { entered.resolve(); await finish.promise; };
    let complete = false;
    const result = db.deleteGrains({}, { async deleteGrain() {} }, "grain").then(() => {
      complete = true;
    });
    await entered.promise;
    await new Promise(resolve => setImmediate(resolve));
    const returnedEarly = complete;
    finish.resolve();
    await result;
    assert.equal(returnedEarly, false);
  });
});
