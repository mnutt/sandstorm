// Test adapter shared by Meteor's server tests and lean/compare.mjs.
import assert from "assert";
import { Mongo } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { SandstormPermissions } from "/imports/sandstorm-permissions/permissions";

async function fixture({ grains, shares }) {
  const db = new SandstormDb();
  db.collections.grains = new Mongo.Collection(null);
  db.collections.apiTokens = new Mongo.Collection(null);
  const docs = grains.map(({ owner, permissionCount, roles = [] }, id) => ({
    _id: "grain" + id,
    userId: String(owner),
    private: true,
    cachedViewInfo: {
      roles,
      permissions: Array.from({ length: permissionCount }, (_, i) => ({ name: "p" + i })),
    },
  }));
  for (const grain of docs) await db.collections.grains.insertAsync(grain);

  // These IDs are local fixture labels. Match the stored token shape used in
  // permissions.tests.js, including the issuing account on parented shares.
  const tokens = [];
  const tokenId = index => "token" + index;
  async function insert(share) {
    const i = tokens.length;
    const parent = typeof share.sharer === "number" ? null : tokens[share.sharer.webkey];
    const token = {
      _id: tokenId(i),
      grainId: docs[share.grain]._id,
      ...(parent === null ? { accountId: String(share.sharer) } :
        { accountId: parent.accountId, parentToken: parent._id }),
      ...(typeof share.recipient === "number" ?
        { owner: { user: { accountId: String(share.recipient) } } } :
        { owner: { webkey: null }, forSharing: true }),
      roleAssignment: share.roleAssignment || { none: null, addPermissionSet: share.permissions || [] },
      revoked: share.revoked,
      requirements: share.requirements.map(({ grain, account, webkey, permissions }) => ({
        permissionsHeld: {
          grainId: docs[grain]._id,
          ...(webkey === undefined ? { accountId: String(account) } : { tokenId: tokenId(webkey) }),
          permissions,
        },
      })),
    };
    tokens.push(token);
    await db.collections.apiTokens.insertAsync(token);
  }

  for (const share of shares) await insert(share);

  async function apply(change) {
    if (Object.hasOwn(change, "grant")) {
      await insert(change.grant);
    } else {
      const token = tokens[change.revoke];
      const count = await db.collections.apiTokens.updateAsync(token._id, { $set: { revoked: true } });
      assert.strictEqual(count, 1, "expected to update " + token._id);
    }
  }

  return { db, docs, tokens, apply };
}

async function checkTable({ db, docs, tokens }, accountCount, id, expected, totals) {
  assert.ok(Array.isArray(expected), id + " expected grain rows");
  assert.strictEqual(expected.length, docs.length, id + " grain count");
  for (const [index, grain] of docs.entries()) {
    const vertices = Array.from({ length: accountCount }, (_, account) => ({
      grain: { _id: grain._id, accountId: String(account) },
    }));
    for (const { _id, grainId, owner } of tokens) {
      if (grainId === grain._id && owner.webkey === null) vertices.push({ token: { _id, grainId } });
    }

    assert.ok(Array.isArray(expected[index]), id + " expected a row for grain " + index);
    assert.strictEqual(expected[index].length, vertices.length, id + " column count");
    for (const [column, vertex] of vertices.entries()) {
      const model = expected[index][column];
      const info = grain.cachedViewInfo;
      const label = id + " " + JSON.stringify(vertex);
      if (model !== null) {
        assert.ok(Array.isArray(model) && model.every(bit => typeof bit === "boolean"), label);
        assert.strictEqual(model.length, info.permissions.length, label + " permission count");
      }

      assert.strictEqual(SandstormPermissions.mayOpenGrain(db, vertex), model !== null,
          label + " mayOpenGrain");
      assert.deepStrictEqual(SandstormPermissions.grainPermissions(db, vertex, info).permissions,
          model, label + " grainPermissions");
      assert.strictEqual(await SandstormPermissions.mayOpenGrainAsync(db, vertex), model !== null,
          label + " mayOpenGrainAsync");
      const result = await SandstormPermissions.grainPermissionsAsync(db, vertex, info);
      assert.deepStrictEqual(result.permissions, model, label + " grainPermissionsAsync");
      if (vertex.token) totals.webkeys++;
      else totals.accounts++;
    }
  }
}

export async function checkPermissionSuite(suite) {
  const legacy = suite.format === "sandstorm.permissions.v1";
  if (!legacy) assert.strictEqual(suite.format, "sandstorm.permissions.v2");
  assert.ok(Array.isArray(suite.cases) && suite.cases.length > 0, "empty permission suite");
  const totals = { accounts: 0, webkeys: 0, changes: 0 };
  for (const entry of suite.cases) {
    const { id, snapshot } = entry;
    assert.ok(typeof id === "string" && id.length > 0, "missing permission case id");
    const changes = legacy ? [] : entry.changes;
    const tables = legacy ? [entry.expected] : entry.expected;
    assert.ok(Array.isArray(changes) && Array.isArray(tables), id + " expected a history");
    assert.strictEqual(tables.length, changes.length + 1, id + " history length");
    const state = await fixture(snapshot);
    await checkTable(state, snapshot.accountCount, id, tables[0], totals);
    for (const [i, change] of changes.entries()) {
      const label = id + " step " + (i + 1) + " " + JSON.stringify(change);
      await state.apply(change);
      await checkTable(state, snapshot.accountCount, label, tables[i + 1], totals);
      totals.changes++;
    }
  }

  return totals;
}
