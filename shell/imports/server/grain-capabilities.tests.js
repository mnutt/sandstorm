import fs from "fs";
import assert from "node:assert/strict";
import { dropGrainCapabilityAndRestart, dropNotificationHandle,
         takeNotification } from "/imports/server/saved-capabilities";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { Mongo } from "meteor/mongo";

describe("dropping a saved grain capability", function () {
  let tokens;
  let drop;
  let backend;
  let calls;
  let releasing;

  beforeEach(async function () {
    const grains = new Mongo.Collection(null);
    tokens = new Mongo.Collection(null);
    const db = new SandstormDb();
    db.collections.grains = grains;
    db.collections.apiTokens = tokens;
    calls = [];
    backend = {
      async shutdownGrain(grainId, userId, keepSessions) {
        calls.push(["shutdown", grainId, userId, keepSessions]);
        assert.equal(await tokens.findOneAsync(releasing), undefined);
      },
      async continueGrain(grainId) {
        calls.push(["start", grainId]);
        return { supervisor: { close() {} } };
      },
    };
    const connection = { sandstormDb: db, sandstormBackend: backend };
    drop = (userId, grainId, tokenId) => {
      releasing = tokenId;
      return dropGrainCapabilityAndRestart.call({ userId, connection }, grainId, tokenId);
    };

    await grains.insertAsync({ _id: "recipient", userId: "owner" });
    const ref = { grainId: "provider", objectId: { appRef: Buffer.from([1]) } };
    for (const id of ["first", "second"]) {
      await tokens.insertAsync({ ...ref, _id: id, owner: { grain: { grainId: "recipient" } } });
    }
  });

  it("drops just the selected reference to an app object and permits a retry", async function () {
    await drop("owner", "recipient", "first");
    await drop("owner", "recipient", "first");
    assert.equal(await tokens.findOneAsync("first"), undefined);
    assert.ok(await tokens.findOneAsync("second"));
    assert.deepEqual(calls, [["shutdown", "recipient", "owner", true], ["start", "recipient"]]);
  });

  it("restarts only once when two releases read the same reference", async function () {
    const both = Promise.withResolvers();
    const find = tokens.findOneAsync.bind(tokens);
    let reads = 0;
    tokens.findOneAsync = async (...args) => {
      const row = await find(...args);
      if (row && row._id === "first") {
        if (++reads === 2) both.resolve();
        await both.promise;
      }

      return row;
    };

    const release = () => drop("owner", "recipient", "first");
    await Promise.all([release(), release()]);
    assert.ok(await tokens.findOneAsync("second"));
    assert.deepEqual(calls, [["shutdown", "recipient", "owner", true], ["start", "recipient"]]);
  });

  if (process.env.SANDSTORM_LEAN_LIFECYCLE) {
    it("matches Lean for repeated and independent saved references", async function () {
      this.timeout(30000);
      const { references } = JSON.parse(fs.readFileSync(process.env.SANDSTORM_LEAN_LIFECYCLE, "utf8"));
      for (const row of references) {
        await tokens.removeAsync({});
        for (const id of row.keys) {
          // The first two rows name the same object. The third names another.
          await tokens.insertAsync({
            _id: String(id), owner: { grain: { grainId: "recipient" } }, grainId: "provider",
            objectId: { appRef: Buffer.from([id < 2 ? 0 : 1]) },
          });
        }
        calls = [];
        for (const id of row.steps) await drop("owner", "recipient", String(id));
        const remaining = (await tokens.find().fetchAsync()).map(t => Number(t._id)).sort();
        assert.deepEqual(remaining, row.remaining, JSON.stringify(row));
        const expected = Array.from({ length: row.restarts }, () =>
          [["shutdown", "recipient", "owner", true], ["start", "recipient"]]).flat();
        assert.deepEqual(calls, expected, JSON.stringify(row));
      }

      console.log("Lean checked %d saved reference histories", references.length);
    });
  }

  it("requires ownership of the grain and a token belonging to that grain", async function () {
    await assert.rejects(drop("other", "recipient", "first"), { error: 403 });
    await tokens.insertAsync({ _id: "unrelated", owner: { grain: { grainId: "other" } } });
    await drop("owner", "recipient", "unrelated");
    assert.ok(await tokens.findOneAsync("first"));
    assert.ok(await tokens.findOneAsync("unrelated"));
    assert.deepEqual(calls, []);
  });
  it("reports a restart failure after dropping the reference", async function () {
    backend.continueGrain = async () => { throw new Error("start failed"); };
    await assert.rejects(drop("owner", "recipient", "first"), { error: "grain-restart-failed" });
    assert.equal(await tokens.findOneAsync("first"), undefined);
  });
});

describe("saved notification handles", function () {
  let db, tokens, notifications, dismissed;
  const handle = id => ({ _id: String(id), frontendRef: { notificationHandle: id < 2 ? "A" : "B" } });
  async function dismiss(db, id) {
    if (await takeNotification(db, id)) dismissed.push(id);
  }

  beforeEach(function () {
    db = new SandstormDb();
    tokens = db.collections.apiTokens = new Mongo.Collection(null);
    notifications = db.collections.notifications = new Mongo.Collection(null);
    dismissed = [];
  });

  it("completes dismissal of the last saved handle before returning", async function () {
    await notifications.insertAsync({ _id: "A" });
    await tokens.insertAsync(handle(0));
    await tokens.insertAsync(handle(1));
    await dropNotificationHandle(db, handle(0), dismiss);
    assert.deepEqual(dismissed, []);
    await dropNotificationHandle(db, handle(1), dismiss);
    assert.deepEqual(dismissed, ["A"]);
  });

  if (process.env.SANDSTORM_LEAN_LIFECYCLE) {
    it("dismisses exactly the notifications that lose their final saved handle", async function () {
      this.timeout(30000);
      const { references } = JSON.parse(fs.readFileSync(process.env.SANDSTORM_LEAN_LIFECYCLE, "utf8"));
      for (const row of references) {
        await notifications.removeAsync({});
        await tokens.removeAsync({});
        dismissed = [];
        for (const key of row.keys) {
          const token = handle(key);
          const id = token.frontendRef.notificationHandle;
          await tokens.insertAsync(token);
          await notifications.upsertAsync(id, { _id: id });
        }
        for (const key of row.steps) await dropNotificationHandle(db, handle(key), dismiss);
        assert.deepEqual(dismissed.sort(), row.dismissed.map(i => ["A", "B"][i]), JSON.stringify(row));
      }

      console.log("Lean checked %d notification histories", references.length);
    });
  }

  it("lets only one concurrent caller process a removed notification", async function () {
    await notifications.insertAsync({ _id: "A" });
    const find = notifications.findOneAsync.bind(notifications);
    const both = Promise.withResolvers();
    let reads = 0;
    notifications.findOneAsync = async query => {
      const row = await find(query);
      if (++reads === 2) both.resolve();
      await both.promise;
      return row;
    };
    await Promise.all([dismiss(db, "A"), dismiss(db, "A")]);
    assert.deepEqual(dismissed, ["A"]);
  });
});
