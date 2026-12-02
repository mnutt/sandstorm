import { rustUserPicture } from "/imports/server/rust-shell-users";
import { MongoInternals } from "meteor/mongo";
import { Meteor } from "meteor/meteor";
import { check, Match } from "meteor/check";
import { createHash } from "node:crypto";
import { SandstormPermissions } from "/imports/sandstorm-permissions/permissions";
import { rustGrainPowerboxContext } from "/imports/server/gateway-router";

const text = (value, fallback = "") => (typeof value === "string" ? value : typeof value?.defaultText === "string" ? value.defaultText : fallback);
const sharingLink = row => row.forSharing && (!row.owner || Object.prototype.hasOwnProperty.call(row.owner, "webkey"));
const visible = row => !row.objectId && (sharingLink(row) || row.owner?.user || row.owner?.grain);
const editable = (row, accountId) => row.accountId === accountId && !row.parentToken &&
  !row.objectId && (sharingLink(row) || !!row.owner?.user);

const revocable = (row, actor) => editable(row, actor) ||
  (row.accountId === actor && !row.parentToken && !row.objectId && !!row.owner?.grain?.grainId);
const roleVersion = row => createHash("sha256").update(JSON.stringify(row.roleAssignment ?? null)).digest("hex");

async function context(db, handle) {
  const { grainId } = await rustGrainPowerboxContext(db, handle.accountId, handle.sessionId);
  if (grainId !== handle.grainId) throw new Meteor.Error(403, "Wrong grain session.");
  return db.collections.grains.findOneAsync(grainId);
}
function roleAssignment(grain, role) {
  if (role === "all") return { allAccess: null };
  if (role === "none") return { none: null };
  const roles = grain.cachedViewInfo?.roles || [];
  if (typeof role !== "string" || !/^(0|[1-9][0-9]*)$/.test(role) || (Number(role) >= roles.length || roles[Number(role)]?.obsolete)) {
    throw new Meteor.Error(400, "Unknown permission role.");
  }
  return { roleId: Number(role) };
}
function roleKey(row) {
  const assignment = row.roleAssignment || { none: null };
  if (assignment.addPermissions?.some(Boolean) || assignment.removePermissions?.some(Boolean)) return "custom";
  if (Object.prototype.hasOwnProperty.call(assignment, "none")) return "none";
  if (Object.prototype.hasOwnProperty.call(assignment, "allAccess")) return "all";
  if (Number.isInteger(assignment.roleId)) return assignment.roleId >= 0 ? String(assignment.roleId) : "custom";
  return "custom";
}

async function activeRows(db, session, grain, actor) {
  const now = new Date();
  const find = selector => db.collections.apiTokens.rawCollection().find({
    grainId: grain._id, revoked: { $ne: true }, suspended: { $ne: true }, trashed: { $exists: false },
    objectId: { $exists: false }, frontendRef: { $exists: false }, ...selector,
    $and: ["expires", "expiresIfUnused"].map(field => ({ $or: [{ [field]: null }, { [field]: { $gt: now } }] })),
  }, { session, projection: { accountId: 1, parentToken: 1, "owner.webkey": 1, "owner.user.accountId": 1,
    "owner.grain.grainId": 1, forSharing: 1, petname: 1, roleAssignment: 1, created: 1 } }).toArray();

  const fetchGroups = async (ids, selector) => {
    const result = [];
    for (let i = 0; i < ids.length; i += 256) {
      for (const row of await find(selector(ids.slice(i, i + 256)))) result.push(row);
    }
    return result;
  };

  async function ownLinks() {
    const selector = { accountId: actor, forSharing: true, "owner.webkey": null };
    if (grain.private) selector.parentToken = { $type: "string" };
    const links = await find(selector);
    const parents = new Map();
    let level = links;
    const queried = new Set(links.map(row => row._id));
    while (level.length) {
      const next = [];
      for (const row of level) {
        parents.set(row._id, row.parentToken);
        if (row.parentToken && !queried.has(row.parentToken)) {
          queried.add(row.parentToken);
          next.push(row.parentToken);
        }
      }
      level = await fetchGroups(next, ids => ({ _id: { $in: ids } }));
    }
    const memo = new Map();
    return links.filter(row => {
      let id = row._id;
      const path = new Set();
      while (id && parents.has(id) && !path.has(id) && !memo.has(id)) { path.add(id); id = parents.get(id); }
      const active = !id || memo.get(id) === true;
      for (const key of path) memo.set(key, active);
      return active && visible(row);
    });
  }

  const own = await ownLinks();
  if (!grain.private) return own;
  const seen = new Set([actor, grain.userId]);
  const seenTokens = new Set();
  let issuers = [actor], parents = [];
  const rows = [];
  while (issuers.length || parents.length) {
    const roots = await fetchGroups(issuers, ids => ({ accountId: { $in: ids }, parentToken: null }));
    const children = await fetchGroups(parents, ids => ({ parentToken: { $in: ids } }));
    issuers = [];
    parents = [];
    for (const row of [...roots, ...children]) {
      if (seenTokens.has(row._id)) continue;
      seenTokens.add(row._id);
      parents.push(row._id);
      const recipient = row.owner?.user?.accountId;
      if (recipient && !seen.has(recipient)) { seen.add(recipient); issuers.push(recipient); }
      if (visible(row)) rows.push(row);
    }
  }
  return rows.concat(own.filter(row => !seenTokens.has(row._id)));
}

export async function rustSharingState(db, handle) {
  await context(db, handle);
  const { client } = MongoInternals.defaultRemoteCollectionDriver().mongo;
  const result = await client.withSession({ snapshot: true }, async session => {
    const grain = await db.collections.grains.rawCollection().findOne({ _id: handle.grainId }, { session,
      projection: { "cachedViewInfo.roles": 1, private: 1, userId: 1 } });
    if (!grain) throw new Meteor.Error(403, "Grain unavailable.");
    return sharingProjection(db, session, handle, grain);
  });
  await context(db, handle);
  return result;
}

async function sharingProjection(db, session, handle, grain) {
  const roles = (grain.cachedViewInfo?.roles || []).map((role, index) => ({
    key: String(index), obsolete: !!role.obsolete, title: text(role.title, "Role " + (index + 1)), description: text(role.description),
  }));
  const defaultRole = (grain.cachedViewInfo?.roles || []).findIndex(role => role.default && !role.obsolete);
  const rows = await activeRows(db, session, grain, handle.accountId);
  rows.sort((a, b) => (b.created?.valueOf() || 0) - (a.created?.valueOf() || 0) || a._id.localeCompare(b._id));
  const recipients = [...new Set(rows.map(row => row.owner?.user?.accountId).filter(Boolean))];
  const profiles = await db.collections.users.rawCollection().find({ _id: { $in: recipients } },
      { session, projection: { "profile.name": 1, "profile.picture": 1, "profile.identicon": 1 } }).toArray();
  const users = new Map(profiles.map(user => [user._id, user]));
  const grants = rows.map(row => {
    const recipient = row.owner?.user?.accountId;
    const user = users.get(recipient);
    return { id: row._id, recipientPictureUrl: rustUserPicture(user), label: text(row.petname, "Unlabeled link"), role: roleKey(row),
      kind: sharingLink(row) ? "link" : recipient ? "person" : "grain",
      recipient: recipient ? text(user?.profile?.name, "Unknown user") : row.owner?.grain ? "Connected grain" : "Anyone with the link",
      editable: editable(row, handle.accountId), revocable: revocable(row, handle.accountId), roleVersion: roleVersion(row), inherited: !!row.parentToken,
      created: row.created instanceof Date ? row.created.toISOString() : "",
    };
  });
  return { roles, defaultRole: defaultRole >= 0 ? String(defaultRole) : "none",
    grants, owner: grain.userId === handle.accountId,
    private: !!grain.private };
}

export async function createRustShare(db, handle, input, beforeWrite) {
  check(input.label, String);
  const grain = await context(db, handle);
  const role = roleAssignment(grain, input.role);
  await beforeWrite();
  return SandstormPermissions.createNewApiToken(db, { accountId: handle.accountId },
    handle.grainId, input.label.trim(), role, { webkey: { forSharing: true } });
}

export async function updateRustShare(db, handle, input, beforeWrite) {
  check(input.id, String);
  check(input.changes, { label: Match.Optional(String), role: Match.Optional(String), expectedLabel: Match.Optional(String), expectedRole: Match.Optional(String), revoked: Match.Optional(Boolean) });
  const changes = input.changes;
  const editsLabel = changes.label !== undefined;
  const editsRole = changes.role !== undefined;
  if (editsLabel !== (changes.expectedLabel !== undefined) || editsRole !== (changes.expectedRole !== undefined) ||
      (changes.revoked !== undefined && (!changes.revoked || editsLabel || editsRole))) {
    throw new Meteor.Error(400, "Invalid sharing update.");
  }
  const grain = await context(db, handle);
  const selector = { _id: input.id, grainId: handle.grainId, accountId: handle.accountId,
    revoked: { $ne: true }, suspended: { $ne: true }, trashed: { $exists: false },
    objectId: { $exists: false }, frontendRef: { $exists: false }, parentToken: null };
  const row = await db.collections.apiTokens.findOneAsync(selector);
  if (!row || !(changes.revoked ? revocable : editable)(row, handle.accountId)) {
    throw new Meteor.Error(403, "This grant cannot be changed by this account.");
  }
  selector.owner = { $eq: row.owner ?? null };
  const conflict = () => new Meteor.Error(409, "This grant changed. Refresh and reopen the editor.");
  const fields = {};
  if (changes.expectedLabel !== undefined) {
    if (changes.expectedLabel !== text(row.petname, "Unlabeled link")) throw conflict();
    selector.petname = { $eq: row.petname ?? null };
  }
  if (changes.expectedRole !== undefined) {
    if (changes.expectedRole !== roleVersion(row)) throw conflict();
    selector.roleAssignment = { $eq: row.roleAssignment ?? null };
  }
  if (changes.label !== undefined) fields.petname = changes.label.trim();
  if (changes.role !== undefined) fields.roleAssignment = roleAssignment(grain, changes.role);
  await beforeWrite();
  if (changes.revoked) {
    if (!await db.setApiTokenFields(selector, { revoked: true })) throw conflict();
  } else if (Object.keys(fields).length) {
    const result = await db.collections.apiTokens.rawCollection().updateOne(selector, { $set: fields });
    if (!result.matchedCount) throw conflict();
  }
  return {};
}
