import { assert } from "chai";
import { Random } from "meteor/random";
import { SandstormDb } from "/imports/sandstorm-db/db";

describe("capability restore", function () {
  it("verifies ancestors and additional requirements before consuming first use", async function () {
    const { hashSturdyRef, insertApiToken, resolveRestoreToken } = await import("/imports/server/persistent");
    const db = new SandstormDb();
    const tokens = db.collections.apiTokens;
    const prerequisite = Random.secret();
    const root = await insertApiToken(db, { owner: { frontend: null },
      parentToken: null, objectId: { appRef: Buffer.from("app reference") }, requirements: [{ tokenValid: prerequisite }] });
    const future = new Date(Date.now() + 60000);
    const child = await insertApiToken(db, { owner: { frontend: null }, parentToken: hashSturdyRef(root),
      parentTokenKey: root, expiresIfUnused: future });
    const holder = Random.secret();
    const restore = () => resolveRestoreToken(db, child, { frontend: null }, [{ userIsAdmin: holder }]);
    const denied = async () => {
      let error;
      try { await restore(); } catch (err) { error = err; }
      assert.equal(error?.error, 403);
      assert.deepEqual((await tokens.findOneAsync(hashSturdyRef(child))).expiresIfUnused, future);
    };
    try {
      await db.collections.users.insertAsync({ _id: holder, type: "account", isAdmin: true });
      await denied();
      await tokens.insertAsync({ _id: prerequisite });
      await db.collections.users.updateAsync(holder, { $set: { suspended: {} } });
      await denied();
      await db.collections.users.updateAsync(holder, { $unset: { suspended: 1 } });
      const restored = await restore();
      assert.equal(restored.leaf.parentTokenKey, root);
      assert.isUndefined(restored.leaf.expiresIfUnused);
      assert.equal(Buffer.from(restored.root.objectId.appRef).toString(), "app reference");
      assert.isUndefined((await tokens.findOneAsync(hashSturdyRef(child))).expiresIfUnused);
    } finally {
      await tokens.removeAsync({ _id: { $in: [prerequisite, hashSturdyRef(root), hashSturdyRef(child)] } });
      await db.collections.users.removeAsync(holder);
    }
  });
});
