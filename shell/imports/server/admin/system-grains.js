import { Meteor } from "meteor/meteor";
import { check, Match } from "meteor/check";
import { Random } from "meteor/random";

Meteor.publish("adminSystemGrains", async function (grainId) {
  check(grainId, Match.Maybe(String));
  const db = this.connection.sandstormDb;
  if (!await db.isAdminById(this.userId)) return [];
  const query = { systemPowerboxGrant: { $exists: true } };
  if (grainId) query._id = grainId;
  const admin = await Meteor.users.find({ _id: this.userId, isAdmin: true },
      { fields: { _id: 1 } }).observeChangesAsync({ removed: () => this.stop() });
  this.onStop(() => admin.stop());
  if (!await db.isAdminById(this.userId)) return [];
  const cursor = db.collections.grains.find(query, { fields: { title: 1 } });
  const handle = await cursor.observeChangesAsync({
    added: (id, fields) => this.added("adminSystemGrains", id, fields),
    changed: (id, fields) => this.changed("adminSystemGrains", id, fields),
    removed: id => this.removed("adminSystemGrains", id),
  });
  this.onStop(() => handle.stop());
  this.ready();
});

Meteor.methods({
  async setSystemGrain(grainId, enabled) {
    check(grainId, String);
    check(enabled, Boolean);
    const db = this.connection.sandstormDb;
    if (!await db.isAdminById(this.userId)) throw new Meteor.Error(403, "Administrator required");

    const grains = db.collections.grains;
    const grain = await grains.findOneAsync(grainId,
        { fields: { userId: 1, trashed: 1, systemPowerboxGrant: 1 } });
    if (enabled) {
      if (!grain || grain.trashed) {
        throw new Meteor.Error(404, "Grain is missing or in the trash");
      }
      if (grain.systemPowerboxGrant) return;
      if (!await db.isAdminById(grain.userId)) {
        throw new Meteor.Error(403, "The grain must be owned by an administrator.");
      }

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
