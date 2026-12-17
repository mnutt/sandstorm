// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

import { Meteor } from "meteor/meteor";
import { check, Match } from "meteor/check";
import { Random } from "meteor/random";
import { collectGrainUsers, reportGrainSize } from "/imports/server/grain-storage";

// Per grain, including SQLite indexes and manifests.
const maxBytes = 1024 * 1024 * 1024;

const failures = {
  missing: [404, "Snapshot no longer exists. Reload the snapshot list."],
  incompatible: [409, "The current app cannot open data from this snapshot's app version."],
  busy: [409, "The grain is busy. Try again in a moment."],
  limit: [409, "Snapshot storage is full. Delete an older snapshot to free space."],
  noSpace: [507, "The server does not have enough disk space for this operation."],
  damaged: [500, "Snapshot data is damaged. Try a different version."],
  unsupported: [400, "The snapshot format, file type or filesystem operation is unsupported."],
  failed: [500, "Snapshot operation failed. Check the server log."],
};

async function requestSnapshot({ backend, grain }, request) {
  const { result } = await backend.cap().grainSnapshot(grain._id, { maxBytes, ...request });
  if (result.error !== "none") {
    const [code, message] = failures[result.error] || failures.failed;
    throw new Meteor.Error(code, message);
  }

  return result;
}

async function updateUsage(db, grainId, result) {
  if (!result.usageKnown) return;
  try {
    await reportGrainSize(db, grainId, result.grainBytes);
  } catch (err) {
    // The operation committed. A failed refresh should never prompt a retry.
    console.error("Failed to refresh grain size", grainId, err);
  }
}

async function checkQuota(db, userId, createsGrain) {
  const user = await db.collections.users.findOneAsync(userId);
  if (!user || !await db.isAccountSignedUpOrDemoAsync(user)) {
    throw new Meteor.Error(403, "Account required.");
  }

  if (createsGrain && await db.isUserOverQuotaAsync(user)) {
    throw new Meteor.Error(402, "Account quota exceeded.");
  }

  if (!createsGrain && !user.isAdmin && await db.isQuotaEnabledAsync()) {
    const quota = await db.getUserQuotaAsync(user);
    if ((user.storageUsage || 0) >= quota.storage) {
      throw new Meteor.Error(402, "Account storage quota exceeded.");
    }
  }
}

// Match continueGrain() when a development package overrides an installed app.
async function activePackage(db, grain) {
  const dev = await db.collections.devPackages.findOneAsync({ appId: grain.appId });
  const pkg = dev || await db.collections.packages.findOneAsync(grain.packageId);
  if (!pkg || (!dev && pkg.status !== "ready")) {
    throw new Meteor.Error(409, "The grain's app is unavailable.");
  }

  return {
    packageId: pkg._id,
    appVersion: pkg.manifest.appVersion,
    minVersion: pkg.manifest.minUpgradableAppVersion || 0,
  };
}

async function checkUnchanged({ db, selector, grain }, pkg) {
  const current = await db.collections.grains.findOneAsync({ ...selector, packageId: grain.packageId });
  if (!current || (await activePackage(db, current)).packageId !== pkg.packageId) {
    throw new Meteor.Error(409, "The grain changed. Reload snapshots and try again.");
  }

  return current;
}

async function captureSnapshot(context, restoreId) {
  const { db, backend, grain } = context;
  await checkQuota(db, grain.userId, false);
  const pkg = await activePackage(db, grain);
  const capture = { id: Random.id(), packageId: pkg.packageId, appVersion: pkg.appVersion };
  const request = restoreId === undefined ? { create: capture } :
      { restore: { id: restoreId, safety: capture, minVersion: pkg.minVersion } };
  await backend.shutdownGrain(grain._id, grain.userId, true);
  await checkUnchanged(context, pkg);
  const result = await requestSnapshot(context, request);
  await updateUsage(db, grain._id, result);
  return { id: capture.id, version: Number(result.version) };
}

async function copySnapshot(context, id) {
  const { db, backend, grain } = context;
  await checkQuota(db, grain.userId, true);
  const pkg = await activePackage(db, grain);
  const destination = Random.id(22);
  const result = await requestSnapshot(context, {
    copy: { id, destination, appVersion: pkg.appVersion, minVersion: pkg.minVersion },
  });
  try {
    const current = await checkUnchanged(context, pkg);
    await db.collections.grains.insertAsync({
      _id: destination,
      userId: grain.userId,
      packageId: current.packageId,
      appId: current.appId,
      appVersion: current.appVersion,
      identityId: current.identityId,
      title: "Copy of " + current.title,
      private: true,
      lastUsed: new Date(),
      size: 0,
      oldUsers: await collectGrainUsers(db, current),
    });
  } catch (err) {
    await backend.deleteGrain(destination, grain.userId);
    throw err;
  }

  await updateUsage(db, destination, result);
  return destination;
}

export async function grainSnapshots(grainId, operation, id = "", title = "") {
  check(grainId, String);
  check(operation, Match.OneOf("create", "list", "copy", "delete", "restore", "rename"));
  check(id, String);
  check(title, String);
  const { sandstormDb: db, sandstormBackend: backend } = this.connection;
  const selector = { _id: grainId, userId: this.userId, trashed: { $exists: false } };
  const grain = this.userId && await db.collections.grains.findOneAsync(selector);
  if (!grain) throw new Meteor.Error(403, "Only the grain owner can manage snapshots.");
  const context = { db, backend, grain, selector };

  switch (operation) {
    case "list": {
      const { snapshots = [] } = await requestSnapshot(context, { list: null });
      return snapshots.map(item => ({
        id: item.id, title: item.title, created: Number(item.created), version: Number(item.version),
        addedBytes: Number(item.addedBytes), restoreVersion: Number(item.restoreVersion),
      }));
    }

    case "create": return captureSnapshot(context);
    case "restore": return captureSnapshot(context, id);
    case "copy": return copySnapshot(context, id);
    case "delete": {
      const result = await requestSnapshot(context, { delete: id });
      await updateUsage(db, grain._id, result);
      return;
    }

    case "rename": {
      title = title.trim();
      if (!title || title.length > 120 || Array.from(title).some(c => c.charCodeAt(0) < 32)) {
        throw new Meteor.Error(400, "Use a single line of up to 120 characters.");
      }

      await requestSnapshot(context, { rename: { id, title } });
    }
  }
}
