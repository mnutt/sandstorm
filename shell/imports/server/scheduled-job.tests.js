import assert from "node:assert/strict";
import { Mongo } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";
import "/imports/sandstorm-db/scheduled-jobs-db";

describe("scheduled job claims", function () {
  // Use the test server's isolated MongoDB to exercise real conditional writes.
  const jobs = new Mongo.Collection("testScheduledJobClaims");
  const db = new SandstormDb();
  db.collections.scheduledJobs = jobs;
  db.removeApiTokens = async () => assert.fail("a stale worker attempted callback cleanup");
  let id;
  let now;
  const read = () => jobs.findOneAsync(id);

  beforeEach(async function () {
    now = Date.now();
    id = await jobs.insertAsync({
      period: "hourly", nextPeriodStart: new Date(now - 1000), callback: "fixture",
    });
  });

  afterEach(async function () {
    await jobs.removeAsync(id);
  });

  it("allows one worker to claim the same ready row, even after retry release", async function () {
    const first = await read();
    const attempts = await Promise.all([1, 2].map(() => db.claimScheduledJob(first, new Date(now))));
    assert.strictEqual(attempts.filter(Boolean).length, 1);
    const winner = attempts.find(Boolean);
    assert.strictEqual(winner.runNumber, 1);
    assert.strictEqual(await db.updateScheduledJobKeepAlive(winner), 1);
    await db.scheduledJobIncrementRetries(winner);
    assert.strictEqual(await db.updateScheduledJobKeepAlive(winner), 0);
    assert.strictEqual(await db.claimScheduledJob(first, new Date(now)), null);
    const retry = await db.claimScheduledJob(await read(), new Date(now));
    assert.strictEqual(retry.runNumber, 2);
    assert.strictEqual(retry.retries, 1);
    await db.recordScheduledJobRan(retry);
    assert.strictEqual(await db.updateScheduledJobKeepAlive(retry), 0);
    const row = await read();
    assert.ok(row.nextPeriodStart > new Date(now));
    assert.strictEqual(row.retries, undefined);
    assert.strictEqual(row.lastKeepAlive, undefined);
  });

  it("rejects a stale candidate if its worker has renewed since the read", async function () {
    const worker = await db.claimScheduledJob(await read(), new Date(now - 300000));
    const [stale] = await db.getReadyScheduledJobs(now, new Date(now - 180000));
    assert.strictEqual(stale._id, id);
    await db.updateScheduledJobKeepAlive(worker);
    assert.strictEqual(await db.claimScheduledJob(stale, new Date(now)), null);
    assert.deepStrictEqual(await db.getReadyScheduledJobs(now, new Date(now - 180000)), []);
  });

  it("ignores late heartbeats, retries, completion and cancellation after takeover", async function () {
    const old = await db.claimScheduledJob(await read(), new Date(now - 300000));
    const current = await db.claimScheduledJob(await read(), new Date(now));
    assert.strictEqual(current.runNumber, 2);
    assert.strictEqual(current.retries, 1);
    const before = await read();
    assert.strictEqual(await db.updateScheduledJobKeepAlive(old), 0);
    await db.scheduledJobIncrementRetries(old);
    await db.recordScheduledJobRan(old);
    await db.deleteScheduledJob(old._id, old.runNumber);
    assert.deepStrictEqual(await read(), before);
  });
});
