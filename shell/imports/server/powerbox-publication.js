import { Meteor } from "meteor/meteor";
import { MongoInternals } from "meteor/mongo";
import { SandstormPermissions } from "/imports/sandstorm-permissions/permissions";

export function powerboxTransaction(body) {
  const { client } = MongoInternals.defaultRemoteCollectionDriver().mongo;
  return client.withSession(tx => tx.withTransaction(() => body(tx),
      { readConcern: { level: "snapshot" }, readPreference: "primary" }));
}

export function liveSessionSelector(id) {
  return { _id: id, denied: { $exists: false }, rustPowerboxClosing: { $ne: true },
    $or: [
      { rustShellLeaseExpires: { $gt: Date.now() } },
      { rustShellLeaseExpires: { $exists: false }, timestamp: { $gt: Date.now() - 180000 } },
    ] };
}

export async function lockPowerboxSession(db, selector, tx) {
  const session = await db.collections.sessions.rawCollection().findOneAndUpdate(selector,
      { $inc: { rustPowerboxRevision: 1 } }, { session: tx, returnDocument: "after", includeResultMetadata: false });
  if (!session) throw new Meteor.Error(403, "Powerbox session ended.");
  return session;
}

export async function requirePowerboxAccount(db, account, tx) {
  if (typeof account !== "string" || !await db.collections.users.rawCollection().findOne({
    _id: account, type: "account", suspended: { $exists: false },
  }, { session: tx, projection: { _id: 1 } })) throw new Meteor.Error(403, "An active account is required.");
}

export async function requirePowerboxAccess(db, vertex, tx) {
  const { permissions } = await SandstormPermissions.grainPermissionsAsync(db,
      vertex, {}, undefined, undefined, tx);
  if (!permissions) throw new Meteor.Error(403, "Grain access ended.");
}

export function grantAuthority(token, view = false) {
  const { _id, created, lastUsed, ...authority } = token;
  // UiView parents are verified by their token ID; encrypted copies of the
  // same parent key differ under different leaf keys.
  if (view) delete authority.parentTokenKey;
  return authority;
}
