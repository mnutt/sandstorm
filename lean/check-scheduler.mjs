import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { promisify } from "node:util";
import { globalDb, jobs, Meteor } from "./scheduler-fixture.mjs";

const imports = new Set(["meteor/meteor", "meteor/check", "./db", "/imports/sandstorm-db/db",
  "/imports/server/persistent", "/imports/server/capnp", "/imports/db-deprecated"]);
const hooks = registerHooks({
  resolve(name, context, next) {
    if (imports.has(name)) {
      return { url: new URL("./scheduler-fixture.mjs", import.meta.url).href, shortCircuit: true };
    }
    const result = next(name, context);
    return name.endsWith(".js") ? { ...result, format: "module" } : result;
  },
});
await import("../shell/imports/sandstorm-db/scheduled-jobs-db.js");
const { schedulePeriodic, scheduleOneShot, runDueJobs } =
    await import("../shell/imports/server/scheduled-job.js");
hooks.deregister();

const now = 1700000000000;
const hour = 3600000;
const ref = { sturdyRef: Buffer.from("fixture") };
const callback = { castAs() { return this; }, async save() { return ref; } };

test("every SchedulingPeriod has a valid first run and next run", async t => {
  let clock = now;
  t.mock.method(Date, "now", () => clock);
  t.mock.method(Math, "random", () => 0.5);
  const schema = readFileSync(new URL("../src/sandstorm/grain.capnp", import.meta.url), "utf8");
  const body = schema.match(/enum SchedulingPeriod\s*\{([^}]+)\}/)[1];
  const periods = Array.from(body.matchAll(/(\w+)\s+@\d+;/g), m => m[1]);
  const hours = { hourly: 1, daily: 24, weekly: 168, monthly: 720, annually: 8760 };
  assert.deepEqual(periods.sort(), Object.keys(hours).sort());
  for (const period of periods) {
    jobs.row = null;
    await schedulePeriodic(globalDb, "grain", {}, callback, period);
    const length = hours[period] * hour;
    const start = now + length / 4;
    assert.equal(jobs.row?.nextPeriodStart.getTime(), start, period);
    clock = start + 1;
    const claimed = await globalDb.claimScheduledJob(structuredClone(jobs.row), new Date(clock));
    await globalDb.recordScheduledJobRan(claimed);
    assert.equal(jobs.row.nextPeriodStart.getTime(), start + length, period);
    clock = now;
  }
});

for (const periodic of [false, true]) {
  test(`${periodic ? "periodic" : "one-shot"} scheduling waits for save and insert and propagates errors`,
      async t => {
    t.mock.method(Date, "now", () => now);
    const save = Promise.withResolvers();
    const insert = Promise.withResolvers();
    const start = cb => periodic
      ? schedulePeriodic(globalDb, "grain", {}, cb, "hourly")
      : scheduleOneShot(globalDb, "grain", {}, cb, "1700000060000000000", "300000000000");
    const write = t.mock.method(jobs, "insertAsync", () => insert.promise);
    let done = false;
    const result = Promise.resolve(start({ ...callback, save: () => save.promise }))
        .then(() => { done = true; });
    await setImmediate();
    assert.equal(done, false);
    assert.equal(write.mock.callCount(), 0);
    save.resolve(ref);
    await setImmediate();
    assert.equal(write.mock.callCount(), 1);
    assert.equal(done, false);
    insert.resolve("job");
    await result;
    assert.equal(done, true);

    write.mock.mockImplementation(async () => { throw new Error("insert failed"); });
    await assert.rejects(start(callback), /insert failed/);
    await assert.rejects(start({ ...callback, async save() { throw new Error("save failed"); } }),
        /save failed/);
  });
}

function installCallback(event) {
  let calls = 0;
  globalThis.restoreInternal = async () => ({
    cap: {
      castAs() { return this; },
      async run() {
        calls++;
        if (event === "failed" || event === "disconnected") {
          throw Object.assign(new Error(event), { kjType: event });
        }
        return { cancelFutureRuns: event === "cancel" };
      },
    },
  });
  return () => calls;
}

test("later polls neither repeat failed one-shots nor exceed five disconnected retries", async t => {
  let clock = now;
  t.mock.method(Date, "now", () => clock);
  t.mock.method(console, "error", () => {});
  t.after(() => { delete globalThis.restoreInternal; });
  for (const event of ["failed", "disconnected"]) {
    const calls = installCallback(event);
    jobs.row = { _id: "job", callback: "fixture", nextPeriodStart: new Date(now - 1) };
    if (event === "disconnected") jobs.row.period = "hourly";
    for (let poll = 0; poll < 8; poll++) {
      clock = now + poll * 5 * 60 * 1000;
      await runDueJobs(clock);
    }
    assert.equal(calls(), event === "failed" ? 1 : 6, event);
  }
});

test("runDueJobs matches the Lean scheduler transitions", async t => {
  t.mock.method(Date, "now", () => now);
  const log = t.mock.method(console, "error", () => {});
  const { stdout } = await promisify(execFile)("lean", ["--run", "Scheduler.lean"],
      { cwd: import.meta.dirname });
  const cases = stdout.trim().split("\n");
  assert.equal(cases.length, 112);
  t.after(() => { delete globalThis.restoreInternal; });
  for (const row of cases) {
    const [kind, retries, stale, event, run, action] = row.split(" ");
    jobs.row = {
      _id: "job", callback: "fixture", nextPeriodStart: new Date(now - 1),
      ...(kind === "hourly" && { period: kind }),
      ...(Number(retries) && { retries: Number(retries) }),
      ...(stale === "true" && { lastKeepAlive: new Date(now - hour) }),
    };
    const calls = installCallback(event);
    await runDueJobs(now);
    assert.equal(calls(), Number(run === "true"), row);
    if (action === "remove") {
      assert.ok(jobs.row === null, row);
    } else {
      assert.equal(jobs.row.lastKeepAlive, undefined, row);
      if (action === "advance") {
        assert.equal(jobs.row.nextPeriodStart.getTime(), now - 1 + hour, row);
        assert.equal(jobs.row.retries, undefined, row);
        const error = run === "false" ? "disconnected" : event === "success" ? undefined : event;
        assert.equal(jobs.row.previousError?.type, error, row);
      } else {
        assert.equal(jobs.row.nextPeriodStart.getTime(), now - 1, row);
        assert.equal("retry-" + jobs.row.retries, action, row);
      }
    }
  }
  for (const call of log.mock.calls) assert.equal(call.arguments[0], "One-shot scheduled job failed:");
});

test("overlapping polls run a one-shot only once before its first heartbeat", async t => {
  t.mock.method(Date, "now", () => now);
  t.mock.method(console, "error", () => {});
  t.after(() => { delete globalThis.restoreInternal; });
  jobs.row = { _id: "job", callback: "fixture", nextPeriodStart: new Date(now - 1) };
  const entered = Promise.withResolvers();
  const finish = Promise.withResolvers();
  let calls = 0;
  globalThis.restoreInternal = async () => ({
    cap: {
      castAs() { return this; },
      run() {
        calls++;
        entered.resolve();
        return finish.promise;
      },
    },
  });
  const first = runDueJobs(now);
  await entered.promise;
  const second = runDueJobs(now + 1000);
  await setImmediate();
  finish.resolve({ cancelFutureRuns: false });
  await Promise.all([first, second]);
  assert.equal(calls, 1, "callbacks for one scheduled occurrence");
  assert.equal(jobs.row, null);
});

test("a callback lookup failure does not block the rest of the queue", async t => {
  t.mock.method(console, "error", () => {});
  t.mock.method(Date, "now", () => now);
  t.after(() => { delete globalThis.restoreInternal; });
  for (const missing of [true, false]) {
    const calls = installCallback("success");
    const lookup = t.mock.method(globalDb, "lookupCallback", async callback => {
      if (callback === "good") return {};
      if (missing) return null;
      throw new Error("simulated lookup failure");
    });
    jobs.rows = ["bad", "good"].map(id => ({
      _id: id, callback: id, nextPeriodStart: new Date(now - 1),
    }));
    await runDueJobs(now);
    assert.equal(calls(), 1);
    assert.deepEqual(jobs.rows.map(row => row._id), ["bad"]);
    assert.equal(jobs.row.lastKeepAlive, undefined);
    lookup.mock.restore();
  }
});

test("a worker that lost the job during restoration never starts its callback", async t => {
  let clock = now;
  t.mock.method(Date, "now", () => clock);
  t.after(() => { delete globalThis.restoreInternal; });
  jobs.row = { _id: "job", callback: "fixture", nextPeriodStart: new Date(now - 1) };
  const entered = Promise.withResolvers();
  const resume = Promise.withResolvers();
  let restores = 0;
  const calls = [];
  globalThis.restoreInternal = async () => {
    const attempt = ++restores;
    if (attempt === 1) {
      entered.resolve();
      await resume.promise;
    }
    return { cap: {
      castAs() { return this; },
      async run() { calls.push(attempt); return {}; },
    } };
  };
  const first = runDueJobs(clock);
  await entered.promise;
  // This worker was suspended long enough to miss all its heartbeats.
  clock += 5 * 60 * 1000;
  await runDueJobs(clock);
  resume.resolve();
  await first;
  assert.deepEqual(calls, [2]);
  assert.equal(jobs.row, null);
});

test("heartbeats protect a slow callback restore across a full polling interval", async t => {
  let clock = now;
  let tick;
  t.mock.method(Date, "now", () => clock);
  t.mock.method(Meteor, "setInterval", fn => { tick = fn; return 1; });
  const clear = t.mock.method(Meteor, "clearInterval", () => {});
  t.after(() => { delete globalThis.restoreInternal; });
  jobs.row = { _id: "job", callback: "fixture", nextPeriodStart: new Date(now - 1) };
  const entered = Promise.withResolvers();
  const resume = Promise.withResolvers();
  const calls = installCallback("success");
  const restore = globalThis.restoreInternal;
  let restores = 0;
  globalThis.restoreInternal = async () => {
    restores++;
    entered.resolve();
    await resume.promise;
    return restore();
  };
  const first = runDueJobs(clock);
  await entered.promise;
  for (let minute = 1; minute <= 5; minute++) {
    clock = now + minute * 60000;
    await tick();
    assert.equal(jobs.row.lastKeepAlive.getTime(), clock);
  }
  const second = runDueJobs(clock);
  await setImmediate();
  resume.resolve();
  await Promise.all([first, second]);
  assert.equal(restores, 1);
  assert.equal(calls(), 1);
  assert.equal(clear.mock.callCount(), 1);
  assert.equal(jobs.row, null);
});

test("two workers match Lean across the heartbeat timeout and intervening writes", async t => {
  let clock;
  t.mock.method(Date, "now", () => clock);
  const { stdout } = await promisify(execFile)("lean", ["--run", "JobClaims.lean"],
      { cwd: import.meta.dirname });
  const cases = stdout.trim().split("\n");
  assert.equal(cases.length, 24);
  for (const row of cases) {
    const [elapsed, event, ready, won, owns] = row.split(" ");
    clock = now;
    jobs.row = {
      _id: "job", callback: "fixture", period: "hourly", nextPeriodStart: new Date(now - 1),
    };
    const observed = structuredClone(jobs.row);
    const first = await globalDb.claimScheduledJob(observed, new Date(clock));
    assert.equal(first.runNumber, 1, row);
    clock += Number(elapsed);
    const [candidate] = await globalDb.getReadyScheduledJobs(clock, new Date(clock - 180000));
    assert.equal(!!candidate, ready === "true", row);

    // Interleave an action by the first worker between the second worker's
    // query and conditional write. Also replay its original ready-row read.
    if (event === "renew") await globalDb.updateScheduledJobKeepAlive(first);
    if (event === "retry") await globalDb.scheduledJobIncrementRetries(first);
    if (event === "advance") await globalDb.recordScheduledJobRan(first);
    const second = candidate && await globalDb.claimScheduledJob(candidate, new Date(clock));
    assert.equal(!!second, won === "true", row);
    assert.equal(await globalDb.claimScheduledJob(observed, new Date(clock)), null, row);
    const before = structuredClone(jobs.row);
    assert.equal(await globalDb.updateScheduledJobKeepAlive(first), Number(owns === "true"), row);
    if (owns === "false") {
      await globalDb.scheduledJobIncrementRetries(first);
      await globalDb.recordScheduledJobRan(first);
      await globalDb.deleteScheduledJob(first._id, first.runNumber);
      assert.deepEqual(jobs.row, before, row);
    }
  }
});
