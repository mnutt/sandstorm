// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

import assert from "node:assert/strict";
import { Mongo } from "meteor/mongo";
import { grainSnapshots } from "./grain-snapshots";

describe("grain snapshots", function () {
  let db;
  let backend;
  let call;
  let requests;
  let stops;

  beforeEach(async function () {
    const collections = {};
    for (const name of ["grains", "users", "apiTokens", "packages", "devPackages"]) {
      collections[name] = new Mongo.Collection(null);
    }

    db = {
      collections,
      async isAccountSignedUpOrDemoAsync() { return true; },
      async isQuotaEnabledAsync() { return true; },
      async isUserOverQuotaAsync() { return "outOfGrains"; },
      async getUserQuotaAsync() { return { grains: 1, storage: 1000 }; },
    };
    await collections.users.insertAsync({ _id: "owner", storageUsage: 50 });
    await collections.packages.insertAsync({
      _id: "pkg", status: "ready", manifest: { appVersion: 7, minUpgradableAppVersion: 3 },
    });
    await collections.grains.insertAsync({
      _id: "grain", userId: "owner", appId: "app", packageId: "pkg", appVersion: 7,
      title: "Document", identityId: "alice", oldUsers: [{ identityId: "bob" }],
    });
    requests = [];
    stops = [];
    backend = {
      cap() { return this; },
      async grainSnapshot(id, request) {
        assert.equal(id, "grain");
        requests.push(request);
        return { result: { error: "none", version: "22" } };
      },
      async shutdownGrain(...args) { stops.push(args); },
    };
    call = (operation, userId = "owner", id = "id", title = "") => grainSnapshots.call({
      userId, connection: { sandstormDb: db, sandstormBackend: backend },
    }, "grain", operation, id, title);
  });

  it("rejects non-owners and trashed grains before contacting the backend", async function () {
    for (const operation of ["list", "create", "restore", "copy", "delete", "rename"]) {
      await assert.rejects(call(operation, "other"), { error: 403 });
    }

    await db.collections.grains.updateAsync("grain", { $set: { trashed: new Date() } });
    await assert.rejects(call("list"), { error: 403 });
    assert.deepEqual(requests, []);
    assert.deepEqual(stops, []);
  });

  it("applies the grain count limit only to copies and still checks storage", async function () {
    await assert.rejects(call("copy"), { error: 402 });
    await call("create");
    const safety = await call("restore");
    assert.equal(safety.version, 22);
    assert.equal(requests[1].restore.minVersion, 3);
    assert.equal(requests[1].restore.safety.appVersion, 7);
    await db.collections.users.updateAsync("owner", { $set: { storageUsage: 1000 } });
    await assert.rejects(call("create"), { error: 402 });
    await assert.rejects(call("restore"), { error: 402 });
    await call("delete");
    assert.equal(stops.length, 2);
  });

  it("uses the active dev package for capture and compatibility checks", async function () {
    await db.collections.devPackages.insertAsync({
      _id: "dev", appId: "app", manifest: { appVersion: 10, minUpgradableAppVersion: 9 },
    });
    await call("create");
    await call("restore");
    assert.equal(requests[0].create.packageId, "dev");
    assert.equal(requests[1].restore.minVersion, 9);
    assert.equal(requests[1].restore.safety.appVersion, 10);
  });

  it("preserves collaborator identity records without copying grants or undoing revocation", async function () {
    db.isUserOverQuotaAsync = async () => false;
    const { apiTokens, users, grains } = db.collections;
    await users.insertAsync({
      _id: "carol", loginCredentials: [{ id: "cred" }], profile: { name: "Carol" },
    });
    await apiTokens.insertAsync({
      _id: "share", grainId: "grain", owner: { user: { accountId: "carol", identityId: "carolId" } },
    });
    await apiTokens.insertAsync({ _id: "cap", owner: { grain: { grainId: "grain" } } });
    await call("create");
    await apiTokens.removeAsync("cap");
    await call("restore");
    assert.equal(await apiTokens.findOneAsync("cap"), undefined);
    assert.ok(await apiTokens.findOneAsync("share"));
    const copyId = await call("copy");
    const copy = await grains.findOneAsync(copyId);
    assert.equal(copy.private, true);
    assert.deepEqual(copy.oldUsers.map(user => user.identityId), ["bob", "carolId"]);
    assert.equal(await apiTokens.find({ grainId: copyId }).countAsync(), 0);
    assert.equal(await apiTokens.find().countAsync(), 1);
  });
});
