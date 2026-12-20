import assert from "node:assert/strict";

// Stand-ins for the fast Node comparison only. The Meteor suite uses its
// own imports and local Mongo.Collection instances with the same adapter.
export const Meteor = { methods() {} };
export const Match = { OneOf() {}, ObjectIncluding() {}, Optional() {}, Where() {} };
export function check() {}
export const Random = undefined;
export const deepEqual = undefined;

export class SandstormDb {
  collections = {};
}

class Collection {
  docs = [];

  async insertAsync(doc) {
    this.docs.push(doc);
  }

  async updateAsync(id, modifier) {
    assert.deepEqual(modifier, { $set: { revoked: true } });
    const index = this.docs.findIndex(doc => doc._id === id);
    if (index === -1) return 0;
    this.docs[index] = { ...this.docs[index], revoked: true };
    return 1;
  }

  find(query) {
    const docs = this.docs.filter(doc => Object.entries(query).every(([field, filter]) => {
      if ("$in" in filter) return filter.$in.includes(doc[field]);
      if ("$ne" in filter) return doc[field] !== filter.$ne;
      if ("$exists" in filter) return Object.hasOwn(doc, field) === filter.$exists;
      throw new Error(`Unexpected selector: ${JSON.stringify(query)}`);
    }));
    return {
      forEach: callback => docs.forEach(callback),
      async fetchAsync() { return docs; },
    };
  }
}

export const Mongo = { Collection };
