// Synthetic callbacks and in-memory scheduled jobs. The scheduler and its database
// methods come from the shell. Meteor, RPC, validation and timers are stubbed.
import assert from "node:assert/strict";

export const Meteor = { publish() {}, setInterval() { return 1; }, clearInterval() {} };
export const Match = { OneOf() {}, ObjectIncluding() {}, Optional() {} };
export function check() {}
export default {
  importSystem() {
    return { minimumSchedulingSlack: 300000000000, ScheduledJob: { Callback: {} } };
  },
};
export async function fetchApiToken(db, callback) {
  return db.lookupCallback(callback);
}

function matches(job, selector) {
  return Object.entries(selector).every(([key, value]) => {
    if (key === "$or") return value.some(branch => matches(job, branch));
    if (value instanceof Date) return job[key]?.getTime() === value.getTime();
    if (typeof value !== "object") return job[key] === value;
    if ("$exists" in value) return Object.hasOwn(job, key) === value.$exists;
    if ("$lt" in value) return job[key] < value.$lt;
    throw new Error("unsupported job selector " + JSON.stringify(selector));
  });
}

export const jobs = {
  rows: [],
  get row() { return this.rows[0] ?? null; },
  set row(doc) { this.rows = doc ? [doc] : []; },
  find(query) {
    const selected = () => this.rows.filter(job => matches(job, query));
    return {
      countAsync: async () => selected().length,
      fetchAsync: async () => structuredClone(selected()),
    };
  },
  async insertAsync(job) { this.row = { _id: "job", ...job }; },
  async findOneAsync(query) { return structuredClone(this.rows.find(job => matches(job, query))); },
  async removeAsync(query) {
    const before = this.rows.length;
    this.rows = this.rows.filter(job => !matches(job, query));
    return before - this.rows.length;
  },
  async updateAsync(selector, update) {
    const row = this.rows.find(job => matches(job, selector));
    if (!row) return 0;
    assert.ok(Object.keys(update).every(op => ["$set", "$inc", "$unset"].includes(op)));
    Object.assign(row, update.$set);
    for (const key in update.$unset) delete row[key];
    for (const key in update.$inc) row[key] = (row[key] || 0) + update.$inc[key];
    return 1;
  },
};

export class SandstormDb {
  static periodicCleanup() {}
  collections = { scheduledJobs: jobs };
  async lookupCallback() { return {}; }
  async removeApiTokens() {}
}
export const globalDb = new SandstormDb();
