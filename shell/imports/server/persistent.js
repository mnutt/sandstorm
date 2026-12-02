// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2016 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

import { MongoInternals } from "meteor/mongo";
import { Meteor } from "meteor/meteor";
import { check } from "meteor/check";
import { pick } from "/imports/shared/collection-utils";
import { Random } from "meteor/random";

import Crypto from "crypto";
import { inMeteor } from "/imports/server/async-helpers";
import Capnp from "/imports/server/capnp";
import { SandstormPermissions, tokenDeadline } from "/imports/sandstorm-permissions/permissions";

const privateDb = Symbol("PersistentImpl.db");
const privateTemplate = Symbol("PersistentImpl.template");
const privateIsSaved = Symbol("PersistentImpl.isSaved");

class PersistentImpl {
  constructor(db, saveTemplate) {
    this[privateDb] = db;
    this[privateTemplate] = saveTemplate;

    // TODO(someday): This may or may not be quite right in cases where we're saving a root token
    //   by copy. Is the copy the "same" capability or not? Today, isSaved() is only used by
    //   wakelock notification handles which are not issued through the powerbox, therefore do not
    //   go through claimRequest(), therefore are not saved by copy, so the point is moot.
    this[privateIsSaved] = !!saveTemplate.parentToken;
  }

  isSaved() {
    // Can be called by subclasses to ask whether or not a record currently exists in the ApiTokens
    // table representing this capability.

    return this[privateIsSaved];
  }

  save(params) {
    return inMeteor(async () => {
      if (!params.sealFor) {
        throw new Error("must specify 'sealFor'");
      }

      const db = this[privateDb];

      const newToken = { ...this[privateTemplate] };
      newToken.owner = params.sealFor;
      if (newToken.owner.user) {
        if (!newToken.accountId || !newToken.grainId) {
          throw new Error("can't save non-UiView with user as owner");
        }

        // Only "accountId" and "title" are allowed to be passed to save().
        const userOwner = pick(newToken.owner.user, "accountId", "title");

        const grain = await db.getGrainAsync(newToken.grainId);
        if (!grain) {
          throw new Error("unknown grain ID");
        }

        userOwner.identityId = await db.getOrGenerateIdentityId(userOwner.accountId, grain);

        // Fill in denormalizedGrainMetadata and upstreamTitle ourselves.
        userOwner.denormalizedGrainMetadata = await db.getDenormalizedGrainInfo(newToken.grainId);

        if (grain.title !== userOwner.title) {
          userOwner.upstreamTitle = grain.title;
        }

        newToken.owner.user = userOwner;
      }

      newToken.created = new Date();
      const sturdyRef = await insertApiToken(db, newToken);

      this[privateIsSaved] = true;
      return { sturdyRef: new Buffer(sturdyRef) };
    });
  }

  // TODO(someday): Implement SystemPersistent.addRequirements().
}

function hashSturdyRef(sturdyRef) {
  return Crypto.createHash("sha256").update(sturdyRef).digest("base64");
}

function generateSturdyRef() {
  return Random.secret();
}

function cryptApiToken(key, entry, cryptIn, cryptOut) {
  // Encrypts or decrypts all fields of an ApiToken.
  // `cryptIn` translates a token in the input to a buffer.
  // `cryptOut` translates a buffer to a token in the output.

  check(key, String);
  check(entry, Object);

  const nonce0 = new Buffer(8);
  nonce0.fill(0);

  const keyBuf = new Buffer(32);
  keyBuf.fill(0);
  keyBuf.write(key, 0, 32, "base64");

  function encrypt0(token) {
    return cryptOut(Capnp.chacha20(cryptIn(token), nonce0, keyBuf));
  }

  if (entry.parentTokenKey) {
    entry.parentTokenKey = encrypt0(entry.parentTokenKey);
  } else if (entry.frontendRef && entry.frontendRef.http) {
    const http = entry.frontendRef.http;
    if (http.auth) {
      const auth = http.auth;
      if (auth.bearer) {
        auth.bearer = encrypt0(auth.bearer);
      } else if (auth.basic) {
        auth.basic.password = encrypt0(auth.basic.password);
      } else if (auth.refresh) {
        auth.refresh = encrypt0(auth.refresh);
      }
    }
  }
}

export function decryptApiToken(key, entry) {
  function bufferToString(buf) {
    // un-pad short secrets
    let size = buf.length;
    while (size > 0 && buf[size - 1] == 0) {
      --size;
    }

    return buf.slice(0, size).toString("utf8");
  }

  cryptApiToken(key, entry, x => x, bufferToString);
  return entry;
}

async function fetchApiToken(db, key, moreQuery) {
  const query = { _id: hashSturdyRef(key) };
  Object.assign(query, moreQuery || {});
  const entry = await db.collections.apiTokens.findOneAsync(query);
  return entry && decryptApiToken(key, entry);
}

async function insertApiToken(db, entry, key) {
  // Adds a new ApiToken to the database. `key`, if specified, *must* be a base64-encoded 256-bit
  // value. If omitted, a key will be generated. Either way, the key is returned, and entry._id
  // is filled in. Also, as a side effect, some fields of `entry` will become encrypted, but
  // ideally callers should not depend on this behavior.

  function stringToBuffer(str) {
    const buf = new Buffer(str, "utf8");
    if (buf.length >= 32) return buf;

    const padded = new Buffer(32);
    padded.fill(0);
    buf.copy(padded);
    return padded;
  }

  if (!key) key = generateSturdyRef();
  entry._id = hashSturdyRef(key);
  cryptApiToken(key, entry, stringToBuffer, x => x);
  await db.collections.apiTokens.insertAsync(entry);
  return key;
}

// Resolve the actual capability and all of its membrane conditions against
// the same snapshot. Only the direct restore chain consumes unused deadlines.
export async function resolveRestoreToken(db, key, ownerPattern, additional, markPublishing = () => {}) {
  const tokens = db.collections.apiTokens.rawCollection();
  const client = MongoInternals.defaultRemoteCollectionDriver().mongo.client;
  return client.withSession(session => session.withTransaction(async () => {
    const seen = new Set();
    const firstUses = [];
    const requirements = [...additional];
    let deadline = Infinity;
    let leaf;
    let currentKey = key;
    let id = hashSturdyRef(key);
    for (;;) {
      if (seen.has(id)) throw new Meteor.Error(403, "Capability has circular ancestry.");
      seen.add(id);
      const row = await tokens.findOne({ _id: id, revoked: { $ne: true }, suspended: { $ne: true },
        trashed: { $exists: false } }, { session, promoteBuffers: true });
      if (!row) throw new Meteor.Error(403, "Capability is no longer available.");
      const token = currentKey == null ? row : decryptApiToken(currentKey, row);
      if (!leaf) {
        check(token.owner, ownerPattern);
        leaf = token;
      }
      deadline = Math.min(deadline, tokenDeadline(token));
      if (deadline <= Date.now()) throw new Meteor.Error(403, "Authorization token expired");
      if (token.expiresIfUnused) firstUses.push(id);
      if (token.requirements != null) {
        if (!Array.isArray(token.requirements)) throw new Meteor.Error(403, "Invalid capability requirements.");
        for (const req of token.requirements) requirements.push(req);
      }
      if (token.parentToken == null) {
        await checkRequirements(db, requirements, session);
        if (deadline <= Date.now()) throw new Meteor.Error(403, "Authorization token expired");
        if (firstUses.length) {
          markPublishing();
          await tokens.updateMany({ _id: { $in: firstUses } }, { $unset: { expiresIfUnused: 1 } }, { session });
          delete leaf.expiresIfUnused;
          delete token.expiresIfUnused;
        }
        return { leaf, root: token };
      }
      id = token.parentToken;
      // Older children store only a parent ID. The next row's encrypted
      // parent key is usable only if we could decrypt that row first.
      currentKey = currentKey == null ? undefined : token.parentTokenKey;
      if (typeof id !== "string" || !id ||
          (currentKey != null && (typeof currentKey !== "string" || hashSturdyRef(currentKey) !== id))) {
        throw new Meteor.Error(403, "Capability parent is invalid.");
      }
    }
  }, { readConcern: { level: "snapshot" }, readPreference: "primary" }));
}

async function checkRequirements(db, requirements, session) {
  if (!await SandstormPermissions.requirementsSatisfied(db, requirements, session)) {
    const reason = requirements.every(req => req.permissionsHeld)
        ? "a user involved in introducing it no longer has the necessary permissions"
        : "its requirements are no longer satisfied";
    throw new Meteor.Error(403, "Capability revoked because " + reason + ".");
  }
}

export {
  PersistentImpl, hashSturdyRef, generateSturdyRef, checkRequirements,
  fetchApiToken, insertApiToken,
};
