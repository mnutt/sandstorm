// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2015 Sandstorm Development Group, Inc. and contributors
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

import { Meteor } from "meteor/meteor";
import { Random } from "meteor/random";
import { check } from "meteor/check";
import { Accounts } from "meteor/accounts-base";
import { pick } from "/imports/shared/collection-utils";

import { SandstormDb } from "/imports/sandstorm-db/db";
import { SandstormBackend } from "/imports/server/backend";
import { withCredentialTransaction } from "./credential-transactions";

const linkedAs = (account, field, id) => account[field]?.some(ref => ref.id === id);

async function retireUnusedAccount(db, session, account) {
  const id = account._id;
  const inUse = () => new Meteor.Error(403, "This credential already logs into another account.");
  if (account.type !== "account" || ("isAdmin" in account && account.isAdmin !== false) || "suspended" in account ||
      account.loginCredentials.length !== 1 ||
      account.nonloginCredentials?.length !== 0 || (account.plan && account.plan !== "free") ||
      account.payments?.id) {
    throw inUse();
  }
  for (const [name, query] of [
    ["grains", { userId: id }],
    ["apiTokens", { $or: [{ accountId: id }, { "owner.user.accountId": id }] }],
    ["contacts", { ownerId: id }],
    ["rustShellBackups", { accountId: id, state: { $ne: "cleanup" }, expires: { $gt: new Date() } }],
  ]) {
    if (await db.collection(name).findOne(query, { session, projection: { _id: 1 } })) {
      throw inUse();
    }
  }

  const actions = db.collection("userActions");
  const packageIds = await actions.distinct("packageId", { userId: id }, { session });
  if (packageIds.length) {
    const defaults = await db.collection("settings").findOne({ _id: "preinstalledApps" },
        { projection: { "value.packageId": 1 }, session });
    const preinstalled = new Set((defaults?.value || []).map(app => app.packageId));
    if (packageIds.some(pkg => typeof pkg !== "string" || !preinstalled.has(pkg))) throw inUse();
    await actions.deleteMany({ userId: id }, { session });
    await db.collection("packages").updateMany({ _id: { $in: packageIds }, status: "ready" },
        { $set: { shouldCleanup: true } }, { session });
  }
  await db.collection("users").deleteOne({ _id: id }, { session });
}

function resumeSelector(hashedToken) {
  const cutoff = Date.now() - Accounts._getTokenLifetimeMs();
  // Accounts accepts both legacy numeric timestamps and BSON dates.
  return { "services.resume.loginTokens": { $elemMatch: {
    hashedToken, $or: [{ when: { $gt: new Date(cutoff) } }, { when: { $gt: cutoff } }],
  } } };
}

async function linkCredential(credentialId, target, allowLogin, inTransaction) {
  return withCredentialTransaction(async (session, db) => {
    const users = db.collection("users");
    const proof = inTransaction && await inTransaction(session);
    const selector = "accountId" in target ? { _id: target.accountId } : resumeSelector(target.loginHash);
    const account = await users.findOne({ ...selector, type: "account", suspended: { $exists: false } },
        { session, projection: { expires: 1, loginCredentials: 1, nonloginCredentials: 1 } });
    if (!account || (account.expires && account.expires <= new Date())) {
      throw new Meteor.Error(403, "Account unavailable.");
    }
    if (linkedAs(account, "loginCredentials", credentialId) ||
        linkedAs(account, "nonloginCredentials", credentialId)) {
      throw new Meteor.Error("alreadyLinked", "This credential is already linked to your account.");
    }
    if (account.expires && (!Meteor.settings.public.allowUninvited || !allowLogin)) {
      throw new Meteor.Error(403, "A demo account needs a permitted login credential to upgrade.");
    }

    // The native shell writes this same document before inspecting ownership.
    const credential = await users.findOneAndUpdate({
      _id: credentialId, type: "credential", suspended: { $exists: false }, expires: { $exists: false },
      profile: { $type: "object" },
    }, { $inc: { rustShellWriteRevision: 1 } }, { session, returnDocument: "after" });
    if (!credential || credential.services?.demo) {
      throw new Meteor.Error(403, "A durable credential is required.");
    }
    const old = await users.findOne({ "loginCredentials.id": credentialId },
        { session, projection: { type: 1, loginCredentials: 1, nonloginCredentials: 1, plan: 1,
          "payments.id": 1, isAdmin: 1, suspended: 1 } });
    if (old) await retireUnusedAccount(db, session, old);

    const shared = await users.findOne({ "nonloginCredentials.id": credentialId },
        { session, projection: { _id: 1 } });
    const login = allowLogin && !shared;
    if (account.expires) {
      if (!login) throw new Meteor.Error(403, "A shared credential cannot upgrade a demo account.");
      const upgradedFromDemo = Date.now();
      const update = { $unset: { expires: 1 }, $set: {
        upgradedFromDemo, profile: credential.profile, loginCredentials: [{ id: credentialId }],
      } };
      // Current demos have no credential. Older demos have a single temporary login.
      if (account.loginCredentials.length) {
        const demoId = account.loginCredentials[0].id;
        if (account.loginCredentials.length !== 1 || !demoId) throw new Meteor.Error(403, "Invalid demo account.");
        const demoted = await users.updateOne({
          _id: demoId, type: "credential", "services.demo": { $exists: true },
        }, { $unset: { expires: 1 }, $set: { upgradedFromDemo } }, { session });
        if (!demoted.matchedCount) throw new Meteor.Error(403, "Demo credential unavailable.");
        update.$addToSet = { nonloginCredentials: { id: demoId } };
      }
      await SandstormDb.fillInProfileDefaultsAsync(credential, credential.profile);
      await users.updateOne({ _id: account._id }, update, { session });
    } else {
      const field = login ? "loginCredentials" : "nonloginCredentials";
      await users.updateOne({ _id: account._id }, { $addToSet: { [field]: { id: credentialId } } }, { session });
    }
    return proof;
  });
}

// An absent allowLogin means unlink. Account mutations always derive their
// target from the authenticated account, including retries after a write conflict.
async function changeCredential(accountId, credentialId, allowLogin) {
  return withCredentialTransaction(async (session, db) => {
    const users = db.collection("users");
    const account = await users.findOne({ _id: accountId, type: "account", suspended: { $exists: false } },
        { session, projection: { loginCredentials: 1, nonloginCredentials: 1, expires: 1 } });
    const login = account && linkedAs(account, "loginCredentials", credentialId);
    if (!account || (account.expires && account.expires <= new Date()) ||
        (!login && !linkedAs(account, "nonloginCredentials", credentialId))) {
      throw new Meteor.Error(403, "This account does not own that credential.");
    }
    if (login && !allowLogin) {
      const others = account.loginCredentials.map(ref => ref.id).filter(id => id !== credentialId);
      const usable = others.length && await users.findOne({ _id: { $in: others }, type: "credential",
        suspended: { $exists: false }, expires: { $exists: false }, "services.demo": { $exists: false },
      }, { session, projection: { _id: 1 } });
      if (!usable) throw new Meteor.Error(403, "Keep at least one login method.");
    }
    const guard = { _id: credentialId, type: "credential" };
    if (allowLogin) Object.assign(guard, {
      suspended: { $exists: false }, expires: { $exists: false }, "services.demo": { $exists: false },
    });
    const credential = await users.updateOne(guard, { $inc: { rustShellWriteRevision: 1 } }, { session });
    if (allowLogin) {
      if (!credential.matchedCount) throw new Meteor.Error(403, "Login credential unavailable.");
      if (await users.findOne({ _id: { $ne: accountId },
        $or: [{ "loginCredentials.id": credentialId }, { "nonloginCredentials.id": credentialId }],
      }, { session, projection: { _id: 1 } })) {
        throw new Meteor.Error(403, "A shared credential cannot be used to log in.");
      }
    }
    const ref = { id: credentialId };
    if (allowLogin === undefined) {
      await users.updateOne({ _id: accountId },
          { $pull: { loginCredentials: ref, nonloginCredentials: ref } }, { session });
    } else if (allowLogin !== login) {
      const [from, to] = login ? ["loginCredentials", "nonloginCredentials"] :
                                 ["nonloginCredentials", "loginCredentials"];
      await users.updateOne({ _id: accountId }, { $pull: { [from]: ref }, $addToSet: { [to]: ref } }, { session });
    }
  });
}

Meteor.methods({
  loginWithCredential: async function (accountUserId) {
    // Logs into the account with ID `accountUserId`. Throws an exception if the current user is
    // not a credential user listed in the account's `loginCredentials` field. This method is not
    // intended to be called directly; client-side code should only invoke it through
    // `Meteor.loginWithCredential()`, which additionally maintains the standard Meteor client-side
    // login state.

    check(accountUserId, String);

    const credentialId = this.userId;
    if (!credentialId) throw new Meteor.Error(403, "Sign in with a credential first.");
    const stamped = Accounts._generateStampedLoginToken();
    const hashed = Accounts._hashStampedToken(stamped);
    let published = false;
    try {
      return await Accounts._loginMethod(this, "loginWithCredential", [accountUserId], "credential", async () => {
        await withCredentialTransaction(async (session, db) => {
          const users = db.collection("users");
          const credential = await users.updateOne({ _id: credentialId, type: "credential",
            "suspended.admin": { $exists: false }, upgradedFromDemo: { $exists: false },
          }, { $inc: { rustShellWriteRevision: 1 } }, { session });
          const account = credential.matchedCount && await users.updateOne({
            _id: accountUserId, type: "account", "loginCredentials.id": credentialId,
            "suspended.admin": { $exists: false }, "suspended.purging": { $ne: true },
          }, { $addToSet: { "services.resume.loginTokens": hashed } }, { session });
          if (!account?.matchedCount) throw new Meteor.Error(403, "Login credential unavailable.");
        });
        published = true;
        return { userId: accountUserId, stampedLoginToken: stamped };
      });
    } catch (error) {
      if (published) {
        await Meteor.users.rawCollection().updateOne({ _id: accountUserId },
            { $pull: { "services.resume.loginTokens": { hashedToken: hashed.hashedToken } } });
      }
      throw error;
    }
  },

  createAccountForCredential: async function () {
    // Creates a new account for the currently-logged-in credential.

    const credentialId = this.userId;
    if (!credentialId) throw new Meteor.Error(403, "Sign in with a credential first.");
    return withCredentialTransaction(async (session, db) => {
      const users = db.collection("users");
      const user = await users.findOneAndUpdate({ _id: credentialId, type: "credential",
        suspended: { $exists: false }, $or: [{ expires: { $exists: false } }, { expires: { $gt: new Date() } }],
      }, { $inc: { rustShellWriteRevision: 1 } }, { session, returnDocument: "after" });
      if (!user || (user.services?.demo && !user.expires)) throw new Meteor.Error(403, "Credential unavailable.");
      const owner = await users.findOne({ $or: [
        { "loginCredentials.id": credentialId }, { "nonloginCredentials.id": credentialId },
      ] }, { session, projection: { loginCredentials: 1, suspended: 1, expires: 1 } });
      if (owner) {
        if (linkedAs(owner, "loginCredentials", credentialId) && !owner.suspended &&
            (!owner.expires || owner.expires > new Date())) return owner._id;
        throw new Meteor.Error(403, "This credential already belongs to an account.");
      }
      const account = { _id: Random.id(), createdAt: new Date(), type: "account",
        loginCredentials: [{ id: credentialId }], nonloginCredentials: [] };
      if (user.services.dev) {
        account.signupKey = "devAccounts";
        if (user.services.dev.isAdmin) account.isAdmin = true;
        if (user.services.dev.hasCompletedSignup) account.hasCompletedSignup = true;
      } else if (user.expires) {
        account.expires = user.expires;
        if (user.appDemoId) account.appDemoId = user.appDemoId;
      }

      // insertUserDoc has no session parameter. Run the same creation and validation
      // hooks, then insert the account on the session that locked its credential.
      await SandstormDb.fillInProfileDefaultsAsync(user, user.profile);
      const prepared = await Accounts._onCreateUserHook({ profile: user.profile, credentialSession: session }, account);
      for (const validate of Accounts._validateNewUserHooks) {
        if (!await validate(prepared)) throw new Meteor.Error(403, "User validation failed.");
      }
      await users.insertOne(prepared, { session });
      return account._id;
    });
  },

  linkCredentialToAccount: async function (token) {
    // Links the credential of the current user to the account that has `token` as a resume token.
    // If the account is a demo account, makes the account durable and gives the credential login
    // access to it.

    check(token, String);

    if (!this.userId) {
      throw new Meteor.Error(403, "Cannot link to account if not logged in.");
    }

    await linkCredential(this.userId, { loginHash: Accounts._hashLoginToken(token) }, true);
  },

  unlinkCredential: async function (accountUserId, credentialId) {
    check(accountUserId, String);
    check(credentialId, String);
    if (!this.userId || accountUserId !== this.userId) {
      throw new Meteor.Error(403, "Sign in to the account to change its credentials.");
    }
    await changeCredential(this.userId, credentialId);
  },

  setCredentialAllowsLogin: async function (credentialId, allowLogin) {
    check(credentialId, String);
    check(allowLogin, Boolean);
    if (!this.userId) throw new Meteor.Error(403, "Not logged in.");
    await changeCredential(this.userId, credentialId, allowLogin);
  },

  logoutCredentialsOfCurrentAccount: async function () {
    // Logs out all credentials that are allowed to log in to the current account.
    const user = await Meteor.userAsync();
    if (user && user.loginCredentials) {
      await Promise.all(user.loginCredentials.map((credential) => {
        return Meteor.users.updateAsync({ _id: credential.id }, { $set: { "services.resume.loginTokens": [] } });
      }));
    }
  },
});

Accounts.linkCredentialToAccount = async function (db, backend, credentialId, accountId, allowLogin, inTransaction) {
  // Links the credential to the account. If the account is a demo account, makes it durable.
  // If `allowLogin` is true, attempts to give the credential login access.
  check(db, SandstormDb);
  check(backend, SandstormBackend);
  check(credentialId, String);
  check(accountId, String);
  check(allowLogin, Boolean);
  return linkCredential(credentialId, { accountId }, allowLogin, inTransaction);
};

Meteor.publish("accountsOfCredential", async function (credentialId) {
  check(credentialId, String);
  if (!await SandstormDb.ensureSubscriberHasCredential(this, credentialId)) return;

  // Map from credential ID to `true` for each credential we've published already.
  const loginCredentials = {};

  const _this = this;
  async function addCredentialsOfAccount(account) {
    for (const credential of account.loginCredentials) {
      if (!(credential.id in loginCredentials)) {
        const user = await Meteor.users.findOneAsync({ _id: credential.id });
        if (user) {
          user.intrinsicName = SandstormDb.getIntrinsicName(user);
          user.loginId = SandstormDb.getLoginId(user);
          user.serviceName = SandstormDb.getServiceName(user);

          const filteredUser = pick(user, "_id", "intrinsicName", "loginId", "serviceName");
          filteredUser.loginAccountId = account._id;
          filteredUser.sourceCredentialId = credentialId;
          _this.added("loginCredentialsOfLinkedAccounts", user._id, filteredUser);
        }

        loginCredentials[credential.id] = true;
      }
    }
  }

  const cursor = Meteor.users.find({
    $or: [
      { "loginCredentials.id": credentialId },
      { "nonloginCredentials.id": credentialId },
    ],
  });

  // Publish initial rows before signaling readiness so clients don't race into
  // `createAccountForCredential()` while linked-account data is still loading.
  const initialAccounts = await cursor.fetchAsync();
  for (const account of initialAccounts) {
    await addCredentialsOfAccount(account);
  }

  const handle = await cursor.observeAsync({
    added: function (account) {
      addCredentialsOfAccount(account).catch((err) => {
        console.error("accountsOfCredential added observer failed:", err);
      });
    },

    changed: function (newAccount, oldAccount) {
      addCredentialsOfAccount(newAccount).catch((err) => {
        console.error("accountsOfCredential changed observer failed:", err);
      });
    },

    removed: function (account) {
      account.loginCredentials.forEach(function (credential) {
        if (credential.id in loginCredentials) {
          _this.removed("loginCredentialsOfLinkedAccounts", credential.id);
          delete loginCredentials[credential.id];
        }
      });
    },
  });
  this.ready();

  this.onStop(function () {
    Promise.resolve(handle).then((h) => {
      if (typeof h === "function") { h(); } else if (h && typeof h.stop === "function") h.stop();
    }).catch((err) => {
      console.error("Failed to stop accountsOfCredential observer:", err);
    });
    Object.keys(loginCredentials).forEach(function (credentialId) {
      delete loginCredentials[credentialId];
    });
  });
});

// A proof-bearing caller must use the transactional writer. A shell with the
// older five-argument link method cannot consume an email proof atomically.
Accounts.linkCredentialWithProof = function (credentialId, accountId, allowLogin, prove) {
  check(credentialId, String);
  check(accountId, String);
  check(allowLogin, Boolean);
  check(prove, Function);
  return linkCredential(credentialId, { accountId }, allowLogin, prove);
};
