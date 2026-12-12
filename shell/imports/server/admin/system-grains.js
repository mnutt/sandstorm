import { Meteor } from "meteor/meteor";
import { check, Match } from "meteor/check";
import { Random } from "meteor/random";

import { SYSTEM_GRAIN_OWNER } from "/imports/sandstorm-db/db";

// Keep privileged subscriptions tied to current membership, including after the initial query.
export async function watchSystemGrainAdmin(sub) {
  if (!sub.userId) return false;
  let active = false;
  const handle = await sub.connection.sandstormDb.activeAdmins([sub.userId]).observeChangesAsync({
    added() { active = true; },
    removed() { active = false; sub.stop(); },
  });
  sub.onStop(() => handle.stop());
  return active;
}

Meteor.publish("adminSystemGrains", async function (grainId) {
  check(grainId, Match.Optional(String));
  if (!await watchSystemGrainAdmin(this)) return [];
  const selector = { userId: SYSTEM_GRAIN_OWNER };
  if (grainId !== undefined) selector._id = grainId;
  return this.connection.sandstormDb.collections.grains.find(selector, {
    fields: { userId: 1, title: 1, packageId: 1, lastUsed: 1, trashed: 1, systemPowerboxGrant: 1, private: 1 },
  });
});

Meteor.methods({
  async setSystemGrainPowerboxAccess(grainId, enabled) {
    check(grainId, String);
    check(enabled, Boolean);
    const db = this.connection.sandstormDb;
    if (!this.userId || !await db.activeAdmins([this.userId]).countAsync()) {
      throw new Meteor.Error(403, "Administrator required");
    }

    const grains = db.collections.grains;
    const grain = await grains.findOneAsync(grainId,
        { fields: { userId: 1, trashed: 1, systemPowerboxGrant: 1 } });
    if (enabled) {
      if (!grain || grain.trashed) {
        throw new Meteor.Error(404, "Grain is missing or in the trash");
      }
      if (grain.userId !== SYSTEM_GRAIN_OWNER) {
        throw new Meteor.Error(403, "Only system-owned grains can be published here.");
      }
      if (grain.systemPowerboxGrant) return;

      const eligible = { _id: grainId, userId: grain.userId, trashed: { $exists: false } };
      const marked = await grains.updateAsync({ ...eligible, systemPowerboxGrant: { $exists: false } },
          { $set: { systemPowerboxGrant: "system-" + Random.id() } });
      if (!marked && !await grains.findOneAsync({ ...eligible, systemPowerboxGrant: { $exists: true } })) {
        throw new Meteor.Error(409, "The grain changed while it was being marked. Try again.");
      }
    } else {
      if (!grain?.systemPowerboxGrant) return;
      const revoked = await grains.updateAsync({ _id: grainId, systemPowerboxGrant: grain.systemPowerboxGrant },
          { $unset: { systemPowerboxGrant: 1 } });
      if (revoked) {
        try {
          await this.connection.sandstormBackend.shutdownGrain(grainId, grain.userId, true);
        } catch (err) {
          console.error("Failed to restart grain after revoking system access", grainId, err);
          throw new Meteor.Error(500, "System access was revoked, but the grain restart failed.");
        }
      }
    }
  },
});
