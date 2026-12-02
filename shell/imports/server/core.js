// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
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
import { Match, check } from "meteor/check";
import { deepEqual, pick } from "/imports/shared/collection-utils";

import { powerboxTransaction, lockPowerboxSession, liveSessionSelector, requirePowerboxAccount, grantAuthority } from "/imports/server/powerbox-publication";
import Crypto from "crypto";
import { atDeadline, SandstormPermissions } from "/imports/sandstorm-permissions/permissions";
import { inMeteor } from "/imports/server/async-helpers";
import { globalFrontendRefRegistry } from "/imports/server/frontend-ref";
import { StaticAssetImpl, IdenticonStaticAssetImpl } from "/imports/server/static-asset";
import { PersistentImpl, hashSturdyRef, generateSturdyRef, resolveRestoreToken,
         checkRequirements, decryptApiToken, encodeApiToken, fetchApiToken, insertApiToken } from "/imports/server/persistent";
import { SandstormBackend } from "/imports/server/backend";
import { hashAppIdForIdenticon } from "/imports/sandstorm-identicons/helpers";
import { globalDb } from "/imports/db-deprecated";
import { schedulePeriodic, scheduleOneShot } from "/imports/server/scheduled-job";
import { makeGatewayRouter } from "/imports/server/gateway-router";
import { makeShellCli } from "/imports/server/shell-cli";
import Capnp from "/imports/server/capnp";

const PersistentHandle = Capnp.importSystem("sandstorm/supervisor.capnp").PersistentHandle;
const SandstormCore = Capnp.importSystem("sandstorm/supervisor.capnp").SandstormCore;
const SandstormCoreFactory = Capnp.importSystem("sandstorm/backend.capnp").SandstormCoreFactory;
const Backend = Capnp.importSystem("sandstorm/backend.capnp").Backend;
const PersistentOngoingNotification = Capnp.importSystem("sandstorm/supervisor.capnp").PersistentOngoingNotification;
const PersistentUiView = Capnp.importSystem("sandstorm/persistentuiview.capnp").PersistentUiView;
const StaticAsset = Capnp.importSystem("sandstorm/util.capnp").StaticAsset;
const SystemPersistent = Capnp.importSystem("sandstorm/supervisor.capnp").SystemPersistent;

class SandstormCoreImpl {
  constructor(db, grainId) {
    this.db = db;
    this.grainId = grainId;
  }

  restore(sturdyRef) {
    return inMeteor(async () => {
      sturdyRef = sturdyRef.toString("utf8");
      return await globalThis.restoreInternal(this.db, sturdyRef,
          { grain: Match.ObjectIncluding({ grainId: this.grainId }) });
    });
  }

  drop(sturdyRef) {
    return inMeteor(async () => {
      sturdyRef = sturdyRef.toString("utf8");
      return await dropInternal(this.db, sturdyRef,
          { grain: Match.ObjectIncluding({ grainId: this.grainId }) });
    });
  }

  makeToken(ref, owner, requirements) {
    return inMeteor(async () => {
      const sturdyRef = await insertApiToken(this.db, {
        grainId: this.grainId,
        objectId: ref,
        owner: owner,
        created: new Date(),
        requirements: requirements,
      });

      return {
        token: new Buffer(sturdyRef),
      };
    });
  }

  makeChildToken(parent, owner, requirements) {
    return inMeteor(async () => {
      // Compute the save ApiToken template.
      return await makeSaveTemplateForChild(this.db, parent.toString(), requirements);
    }).then(saveTemplate => {
      // Create a dummy PersistentImpl and invoke its own save() method.
      return new PersistentImpl(this.db, saveTemplate).save({ sealFor: owner });
    }).then(saveResult => {
      // Transform to expected result structure.
      return { token: saveResult.sturdyRef };
    });
  }

  getOwnerNotificationTarget() {
    const grainId = this.grainId;
    return {
      owner: {
        addOngoing: (displayInfo, notification) => {
          return inMeteor(async () => {
            const grain = await this.db.collections.grains.findOneAsync({ _id: grainId });
            if (!grain) {
              throw new Error("Grain not found.");
            }

            const castedNotification = notification.castAs(PersistentOngoingNotification);
            const wakelockToken = (await castedNotification.save()).sturdyRef.toString("utf8");

            // We have to close both the casted cap and the original. Perhaps this should be fixed in
            // node-capnp?
            castedNotification.close();
            notification.close();
            const notificationId = await this.db.collections.notifications.insertAsync({
              ongoing: wakelockToken,
              grainId: grainId,
              userId: grain.userId,
              text: displayInfo.caption,
              timestamp: new Date(),
              isUnread: true,
            });

            return {
              handle: await globalThis.globalFrontendRefRegistry.create(this.db,
                  { notificationHandle: notificationId }),
            };
          });
        },
      },
    };
  }

  backgroundActivity(event) {
    return inMeteor(() => {
      return globalThis.logActivity(this.grainId, null, event);
    });
  }

  async reportGrainSize(bytes) {
    bytes = parseInt(bytes);  // int64s are stringified but precision isn't critical here

    const result = await this.db.collections.grains.rawCollection().findOneAndUpdate(
        { _id: this.grainId },
        { $set: { size: bytes } },
        { projection: { _id: 1, userId: 1, size: 1 }, returnDocument: "before" });
    const grain = result && result.value !== undefined ? result.value : result;

    if (!grain) {
      throw new Error("Grain not found.");
    }

    // If the grain did not have a "size" field before the update, then it is a grain created
    // before per-grain size tracking was implemented. In that case, we don't want to update the
    // user record because it may already be counting the grain (specifically on Blackrock, where
    // whole-user size counting has existed for some time).
    if (await this.db.isQuotaEnabledAsync() && ("size" in grain)) {
      // Update the user record, too. Note that we periodically recompute the user's storage usage
      // from scratch as well, so this doesn't have to be perfectly reliable.
      const diff = bytes - (grain.size || 0);
      await this.db.collections.users.updateAsync(grain.userId, { $inc: { storageUsage: diff } });
    }
  }

  getIdentityId(identity) {
    return globalThis.unwrapFrontendCap(identity, "identity", async (accountId) => {
      const grain = await this.db.getGrainAsync(this.grainId);
      if (!grain) {
        throw new Error("Grain not found.");
      }
      const identityId = await this.db.getOrGenerateIdentityId(accountId, grain);
      return { id: new Buffer(identityId, "hex") };
    });
  }

  schedule(scheduledJob) {
    const {name, callback, schedule} = scheduledJob;
    if(scheduledJob.schedule.periodic !== undefined) {
      return schedulePeriodic(
        this.db,
        this.grainId,
        name,
        callback,
        schedule.periodic
      )
    } else if(schedule.oneShot !== undefined) {
      const {when, slack} = schedule.oneShot;
      return scheduleOneShot(
        this.db,
        this.grainId,
        name,
        callback,
        when,
        slack,
      )
    } else {
      const err = new Error("Unimplemented schedule type");
      err.kjType = 'unimplemented';
      throw err;
    }
  }
}

const makeSandstormCore = (db, grainId) => {
  return new Capnp.Capability(new SandstormCoreImpl(db, grainId), SandstormCore);
};

class NotificationHandle extends PersistentImpl {
  // TODO(cleanup): Move to a different file.

  constructor(db, saveTemplate, notificationId) {
    super(db, saveTemplate);
    this.notificationId = notificationId;
    this.db = db;
  }

  close() {
    return inMeteor(async () => {
      if (!this.isSaved()) {
        await dismissNotification(this.db, this.notificationId);
      }
    });
  }
}

class PersistentUiViewImpl extends PersistentImpl {
  // TODO(cleanup): Move out of core.js.

  constructor(db, saveTemplate, grainId) {
    super(db, saveTemplate);
    check(grainId, String);
    this._db = db;
    this._grainId = grainId;
  }

  getViewInfo() {
    return inMeteor(async () => {
      const grain = await this._db.getGrainAsync(this._grainId);
      if (!grain || grain.trashed) {
        throw new Error("grain no longer exists");
      }

      let pkg = await this._db.getPackage(grain.packageId) ||
        await globalDb.collections.devPackages.findOneAsync({ appId: grain.appId }) ||
        {};

      const manifest = pkg.manifest || {};

      const viewInfo = grain.cachedViewInfo || {};

      if (!viewInfo.appTitle) {
        viewInfo.appTitle = manifest.appTitle || {};
      }

      if (!viewInfo.grainIcon) {
        const grainIcon = ((manifest.metadata || {}).icons || {}).grain;
        if (grainIcon) {
          viewInfo.grainIcon = new Capnp.Capability(new StaticAssetImpl(grainIcon.assetId),
                                                    StaticAsset);
        } else {
          const hash = hashAppIdForIdenticon(pkg.appId);
          viewInfo.grainIcon = new Capnp.Capability(new IdenticonStaticAssetImpl(hash, 24),
                                                    StaticAsset);
        }
      }

      return viewInfo;
    });
  }

  // All other UiView methods are currently unimplemented, which, while not strictly correct,
  // results in the same overall behavior, since users can't call restore() on a PersistentUiView,
  // and grains can't call methods on UiViews because they lack the "is human" pseudopermission.
}

const makePersistentUiView = async function (db, saveTemplate, grainId) {
  check(grainId, String);

  // Verify that the grain exists and hasn't been trashed.
  const grain = await db.getGrainAsync(grainId);
  if (!grain || grain.trashed) {
    throw new Meteor.Error(404, "grain not found");
  }

  return new Capnp.Capability(new PersistentUiViewImpl(db, saveTemplate, grainId),
                              PersistentUiView);
};

// Called only by the trusted app router after it validates the grant in Mongo.
async function materializePowerboxDriver(db, leafKey, { target, parents, template }) {
  decryptApiToken(leafKey, template);

  let key = leafKey;
  for (const parent of parents) {
    if (!key || !parent.key) {
      key = undefined;
      break;
    }
    key = decryptApiToken(key, { parentTokenKey: parent.key }).parentTokenKey;
    if (hashSturdyRef(key) !== parent.id) throw new Error("Invalid Powerbox parent key");
  }
  if (key) {
    decryptApiToken(key, target);
  } else if (target.frontendRef.http?.auth && Object.keys(target.frontendRef.http.auth)
      .some(field => ["bearer", "basic", "refresh"].includes(field))) {
    throw new Error("Missing Powerbox parent key");
  }

  return { cap: globalFrontendRefRegistry.restore(db, template, target.frontendRef) };
}

globalFrontendRefRegistry.register({
  frontendRefField: "notificationHandle",

  restore(db, saveTemplate, notificationId) {
    return new Capnp.Capability(new NotificationHandle(db, saveTemplate, notificationId),
                                PersistentHandle);
  },
});

async function dismissNotification(db, notificationId, callCancel) {
  const notification = await db.collections.notifications.findOneAsync({ _id: notificationId });
  if (notification) {
    if (notification.ongoing) {
      const token = notification.ongoing;
      const selector = { _id: hashSturdyRef(token), grainId: notification.grainId,
        owner: { frontend: null }, "objectId.wakeLockNotification": { $exists: true } };
      const wake = await db.collections.apiTokens.findOneAsync(selector);
      if (wake) {
        await globalThis.globalBackend.cap().finishWakeLock(notification.grainId,
            wake.objectId.wakeLockNotification, Buffer.from(token), !!callCancel);
      }

      // Keep the supervisor callback outside the retryable Mongo transaction.
      const client = MongoInternals.defaultRemoteCollectionDriver().mongo.client;
      await client.withSession(session => session.withTransaction(async () => {
        await db.collections.apiTokens.rawCollection().deleteOne(selector, { session });
        await db.collections.notifications.rawCollection().deleteOne(
            { _id: notificationId, ongoing: token }, { session });
      }));
      return;
    }

    await db.collections.notifications.removeAsync({ _id: notificationId });
    if (notification.appUpdates) {
      Object.keys(notification.appUpdates).forEach((appId) => {
        db.deleteUnusedPackages(appId).catch((err) => {
          console.error("Failed deleting unused packages after dismissNotification:", err);
        });
      });
    }
  }
}

export async function dismissNotificationForUser(db, userId, notificationId) {
  // This will remove notifications from the database and from view of the user.
  // For ongoing notifications, it will begin the process of cancelling and dropping them from
  // the app.

  check(notificationId, String);

  const notification = await db.collections.notifications.findOneAsync({ _id: notificationId });
  if (!notification) {
    throw new Meteor.Error(404, "Notification id not found.");
  } else if (!userId || notification.userId !== userId) {
    throw new Meteor.Error(403, "Notification does not belong to current user.");
  } else {
    await dismissNotification(db, notificationId, true);
  }
}

export async function readNotificationsForUser(db, userId, notificationId) {
  // Omit the ID to mark all notifications; individual reads retain account scoping.
  if (!userId) {
    throw new Meteor.Error(403, "User not logged in.");
  }

  if (notificationId !== undefined) check(notificationId, String);
  await db.collections.notifications.updateAsync(
    notificationId === undefined ? { userId } : { userId, _id: notificationId },
    { $set: { isUnread: false } },
    { multi: true });
}

Meteor.methods({
  async dismissNotification(notificationId) {
    return dismissNotificationForUser(this.connection.sandstormDb, this.userId, notificationId);
  },
  async readAllNotifications() {
    return readNotificationsForUser(this.connection.sandstormDb, this.userId);
  },

  async acceptPowerboxOffer(sessionId, sturdyRef, sessionToken) {
    const db = this.connection.sandstormDb;
    check(sessionId, String);
    check(sturdyRef, String);
    check(sessionToken, Match.OneOf(String, null, undefined));

    return powerboxTransaction(async tx => {
      if (!sessionToken) await requirePowerboxAccount(db, this.userId, tx);
      await lockPowerboxSession(db, { ...liveSessionSelector(sessionId),
        ...(sessionToken ? { hashedToken: hashSturdyRef(sessionToken) } : { userId: this.userId }) }, tx);
      const tokens = db.collections.apiTokens.rawCollection();
      const tokenId = hashSturdyRef(sturdyRef);
      const seal = { _id: tokenId, "owner.clientPowerboxOffer.sessionId": sessionId };
      const pending = await tokens.findOne(seal, { session: tx, promoteBuffers: true });
      if (!pending) throw new Meteor.Error(404, "No such offer.");
      if (!await SandstormPermissions.requirementsSatisfied(db, [{ tokenValid: tokenId }], tx)) {
        throw new Meteor.Error(403, "Powerbox grant ended.");
      }
      const token = decryptApiToken(sturdyRef, pending);
      token.owner = { webkey: null };
      let key = generateSturdyRef();
      let existing;
      if (sessionToken && token.parentToken) {
        key = Crypto.createHash("sha256").update(sessionToken).update(token.parentToken).digest("base64url");
        const authority = grantAuthority(token);
        const { BSON } = MongoInternals.NpmModules.mongodb.module;
        for (let attempt = 0; attempt < 2; attempt++) {
          existing = await tokens.findOne({ _id: hashSturdyRef(key) }, { session: tx, promoteBuffers: true });
          if (!existing || deepEqual(authority, grantAuthority(decryptApiToken(key, existing)))) break;
          existing = null;
          key = attempt === 0 ? Crypto.createHmac("sha256", sessionToken)
              .update("powerbox-offer-v2").update(BSON.serialize(authority)).digest("base64url") : generateSturdyRef();
        }
      }
      if (!existing) await tokens.insertOne(encodeApiToken(token, key), { session: tx });
      await tokens.deleteOne(seal, { session: tx });
      return key;
    });
  },

});

const makeSaveTemplateForChild = async function (db, parentToken, requirements, parentTokenInfo) {
  // Constructs (part of) an ApiToken record appropriate to be used when save()ing a capability
  // that was originally created by restore()ing `parentToken`. This fills in everything that is
  // appropriate to fill in based only on the parent. Some fields -- especially `owner`, `created`,
  // and `_id` -- obviously cannot be filled in until `save()` is called.
  //
  // `parentToken` is the raw SturdyRef of the parent.
  //
  // `requirements` is a list of MembraneRequirements that should be added to any children.
  //
  // `parentTokenInfo` is the ApiToken record for `parentToken`. Provide this only if you have
  // it handy; if omitted it will be looked up.

  parentTokenInfo = parentTokenInfo || await fetchApiToken(db, parentToken);
  if (!parentTokenInfo) {
    throw new Error("no such token");
  }

  const parentOwner = parentTokenInfo.owner || {};

  let saveTemplate;
  if (parentOwner.clientPowerboxRequest || parentOwner.clientPowerboxOffer) {
    // Saving this token should make a copy of the restored token, rather than make a child
    // token.

    saveTemplate = { ...parentTokenInfo };

    // Don't copy over fields that should be determined at save() time.
    delete saveTemplate._id;
    delete saveTemplate.owner;
    delete saveTemplate.created;
  } else {
    if (parentTokenInfo.accountId) {
      // A UiView token. Need to denormalize some fields from the parent.
      saveTemplate = pick(parentTokenInfo, "grainId", "accountId");

      // By default, a save()d copy should have the same permissions, so set an allAccess role
      // assignment.
      saveTemplate.roleAssignment = { allAccess: null };
    } else {
      // A non-UiView child token.
      saveTemplate = {};
    }

    // Saved token should be a child of the restored token.
    saveTemplate.parentToken = parentTokenInfo._id;

    // Will be encrypted on save().
    saveTemplate.parentTokenKey = parentToken;
  }

  if (requirements) {
    // Append additional requirements requested by caller.
    requirements = requirements.filter(req => {
      // Filter out redundant requirement that the parent token is valid.
      return req.tokenValid !== saveTemplate.parentToken;
    });

    saveTemplate.requirements = (saveTemplate.requirements || []).concat(requirements);
  }

  return saveTemplate;
};

class RestoreObserver {
  constructor() {
    this.revokers = [];
  }

  close() {
    this.handle?.stop();
    this.stopDeadline?.();
    if (this.revokers) {
      this.revokers.forEach(revoker => revoker.close());
      this.revokers = null;
    }
  }

  dropWhenRevoked(revoker) {
    if (this.revokers) {
      this.revokers.push(revoker);
    } else {
      revoker.close();
    }
  }
}

globalThis.restoreInternal = async (db, originalToken, ownerPattern, requirements = [], markPublishing = () => {}) => {
  const { leaf: originalTokenInfo, root: token, chain } =
      await resolveRestoreToken(db, originalToken, ownerPattern, requirements, markPublishing, { prepare: true });
  markPublishing();
  async function confirm(restored) {
    try {
      await resolveRestoreToken(db, originalToken, ownerPattern, requirements, markPublishing, { expected: chain });
      return restored;
    } catch (error) {
      restored.cap.close();
      throw error;
    }
  }

  if (token.objectId) {
    if (token.objectId.wakeLockNotification != null) {
      if (requirements.length) throw new Meteor.Error(403, "Wake locks cannot carry additional requirements.");
      const restored = await globalThis.globalBackend.useGrain(token.grainId, supervisor =>
        supervisor.restore(token.objectId, [], Buffer.from(originalToken, "utf8")));
      return confirm(restored);
    }

    const observer = new RestoreObserver();
    const persisted = [...requirements];
    // A temporary Powerbox leaf is copied when saved. Its permanent parent
    // and copied requirements must also travel with caps returned by app methods.
    if (originalTokenInfo.owner?.clientPowerboxRequest || originalTokenInfo.owner?.clientPowerboxOffer) {
      persisted.push(...(originalTokenInfo.requirements || []));
      if (originalTokenInfo.parentToken) persisted.push({ tokenValid: originalTokenInfo.parentToken });
    } else {
      persisted.push({ tokenValid: hashSturdyRef(originalToken) });
    }
    const template = await makeSaveTemplateForChild(db, originalToken, requirements, originalTokenInfo);
    delete template.expiresIfUnused;
    if (template.expires) observer.stopDeadline = atDeadline(+template.expires, () => observer.close());
    function saveObject(owner, conditions, objectId) {
      return inMeteor(async () => {
        if (!owner || owner.user) throw new Meteor.Error(403, "Invalid app object owner.");
        const grant = objectId === undefined ? { ...template } :
            { grainId: token.grainId, objectId: { appRef: objectId }, expires: template.expires || null };
        grant.requirements = [...(objectId === undefined ? template.requirements || [] : persisted)];
        for (const req of conditions || []) {
          if (!grant.requirements.some(other => deepEqual(req, other))) grant.requirements.push(req);
        }
        const key = generateSturdyRef();
        await powerboxTransaction(async tx => {
          if (!observer.revokers || (template.expires && +template.expires <= Date.now())) {
            throw new Meteor.Error(403, "Capability revoked.");
          }
          await checkRequirements(db, [...persisted, ...grant.requirements], tx);
          await db.collections.apiTokens.rawCollection().insertOne(
              encodeApiToken({ ...grant, owner, created: new Date() }, key), { session: tx });
        });
        return { token: Buffer.from(key) };
      });
    }
    const persistence = {
      save: (owner, conditions) => saveObject(owner, conditions),
      saveDerived: (objectId, owner, conditions) => saveObject(owner, conditions, objectId),
    };
    try {
      const proof = await SandstormPermissions.observeRequirements(db,
          persisted, () => observer.close());
      observer.handle = proof.observeHandle;
      if (!proof.permissions || !observer.revokers) throw new Meteor.Error(403, "Capability revoked.");
      const result = await globalThis.globalBackend.useGrain(token.grainId, async supervisor => {
        const { cap: raw, persistsClaimDescendants } = await supervisor.restore(
            token.objectId, [], Buffer.from(originalToken, "utf8"), persistence);
        if (!persistsClaimDescendants) {
          raw.close();
          throw new Meteor.Error(503, "The provider supervisor needs to restart to restore this object.");
        }
        const persistent = raw.castAs(SystemPersistent);
        try {
          return await persistent.addRequirements(persisted, observer);
        } finally {
          persistent.close();
          raw.close();
        }
      });
      await confirm(result);
      if (!observer.revokers) {
        result.cap.close();
        throw new Meteor.Error(403, "Capability revoked.");
      }
      return result;
    } catch (err) {
      observer.close();
      throw err;
    }
  } else {
    // Construct a template ApiToken for use if the restored capability is save()d later.
    const saveTemplate = await makeSaveTemplateForChild(db, originalToken, requirements, originalTokenInfo);

    delete saveTemplate.expiresIfUnused;
    if (token.frontendRef) {
      // A token which represents a capability implemented by a pseudo-driver.

      if (token.frontendRef.notificationHandle !== undefined) {
        // Dropping an unpublished notification handle can dismiss the notification.
        await resolveRestoreToken(db, originalToken, ownerPattern, requirements, markPublishing, { expected: chain });
        return { cap: globalFrontendRefRegistry.restore(db, saveTemplate, token.frontendRef) };
      }
      const cap = await globalThis.globalFrontendRefRegistry.restore(db, saveTemplate, token.frontendRef);
      return confirm({ cap });
    } else if (token.grainId) {
      // It's a UiView.

      // If a grain is attempting to restore a UiView, it gets a UiView which filters out all
      // the method calls.  In the future, we may allow grains to restore UiViews that pass along the
      // "is human" pseudopermission (say, to allow an app to proxy all requests to some grain and
      // do some transformation), which will return a different capability.
      return confirm({ cap: await makePersistentUiView(db, saveTemplate, token.grainId) });
    } else {
      throw new Meteor.Error(500, "Unknown token type. ID: " + token._id);
    }
  }
};

async function dropInternal(db, sturdyRef, ownerPattern) {
  // Drops `sturdyRef`, checking first that its owner matches `ownerPattern`.

  const token = await fetchApiToken(db, sturdyRef);
  if (!token) {
    return;
  }

  if (!Match.test(token.owner, ownerPattern)) {
    // The caller of `drop()` does not own the token. From the caller's perspective, this means
    // that there is actually nothing to be dropped. For example, perhaps a grain got backed up
    // and restored, and now is trying to drop one of its pre-backup tokens. The call to
    // `SandstormApi.drop()` should succeed, behaving exactly as if the token was not found.
    return;
  }

  const hashedSturdyRef = token._id;
  // TODO(soon): Revoke OAuth tokens.

  if (token.frontendRef && token.frontendRef.notificationHandle) {
    const notificationId = token.frontendRef.notificationHandle;
    await db.removeApiTokens({ _id: hashedSturdyRef });
    const anyToken = await db.collections.apiTokens.findOneAsync(
        { "frontendRef.notificationHandle": notificationId });
    if (!anyToken) {
      // No other tokens referencing this notification exist, so dismiss the notification
      dismissNotification(db, notificationId).catch((err) => {
        console.error("Error dismissing notification:", err);
      });
    }
  } else if (token.objectId) {
    await globalThis.globalBackend.useGrain(token.grainId, (supervisor) => {
      return supervisor.drop(token.objectId, Buffer.from(sturdyRef));
    });

    await db.removeApiTokens({ _id: hashedSturdyRef });
  } else {
    await db.removeApiTokens({ _id: hashedSturdyRef });
  }

  await dropSavedReference(db, token);
}

const startupCompleted = new Promise((resolve, reject) => {
  Meteor.startup(resolve);
});

class SandstormCoreFactoryImpl {
  constructor(db) {
    this.db = db;
  }

  getSandstormCore(grainId) {
    return { core: makeSandstormCore(this.db, grainId) };
  }

  getGatewayRouter() {
    return startupCompleted.then(() => {
      return { router: makeGatewayRouter(materializePowerboxDriver) };
    });
  }

  getShellCli() {
    return startupCompleted.then(() => {
      return { shellCli: makeShellCli() };
    });
  }
}

function makeSandstormCoreFactory(db) {
  return new Capnp.Capability(new SandstormCoreFactoryImpl(db), SandstormCoreFactory);
}

// Start up the backend.
const sandstormCoreFactory = makeSandstormCoreFactory(globalDb);
const backendAddress = { capabilityStreamFd: parseInt(process.env.SANDSTORM_BACKEND_HANDLE) };
let sandstormBackendConnection = Capnp.connect(backendAddress, sandstormCoreFactory);
let sandstormBackend = sandstormBackendConnection.restore(null, Backend);

globalThis.globalBackend = new SandstormBackend(globalDb, sandstormBackend);
globalThis.globalBackend._backendConnection = sandstormBackendConnection;  // ... don't GC this, please.
Meteor.onConnection((connection) => {
  connection.sandstormBackend = globalThis.globalBackend;
});

globalThis.unwrapFrontendCap = (cap, type, callback) => {
  // Expect that `cap` is a Cap'n Proto capability implemented by the frontend as a frontendRef
  // with the given type (the name of one of the fields of frontendRef). Unwraps the capability
  // and then calls callback() with the `frontendRef[type]` descriptor object as
  // the paramater. The callback runs in a Meteor fiber, but this function can be called from
  // anywhere. The function returns a Promise for the result of the callback.
  //
  // (The reason for the callback, rather than just returning a Promise for the descriptor, is
  // so that you don't have to do your own inMeteor() dance.)

  // For now, we save() the capability and then dig through ApiTokens to find where it leads.
  // TODO(cleanup): In theory we should be using something like CapabilityServerSet, but it is
  //   not available in Javascript yet and even if it were, it wouldn't work in the case where
  //   there are multiple front-end replicas, since the capability could be on a different
  //   replica.

  return cap.castAs(SystemPersistent).save({ frontend: null }).then(saveResult => {
    return inMeteor(async () => {
      let tokenInfo = await fetchApiToken(globalDb, saveResult.sturdyRef.toString("utf8"));

      // Delete the token now since it's not needed.
      await globalDb.collections.apiTokens.removeAsync(tokenInfo._id);

      for (;;) {
        if (!tokenInfo) throw new Error("missing token?");
        if (!tokenInfo.parentToken) break;
        if (typeof tokenInfo.parentTokenKey === "string") {
          tokenInfo = await fetchApiToken(globalDb, tokenInfo.parentTokenKey);
        } else {
          // Hmm, parentTokenKey doesn't exist or is still encrypted. We can't decrypt the parent
          // but we can still fetch it in encrypted format.
          tokenInfo = await globalDb.collections.apiTokens.findOneAsync(tokenInfo.parentToken);
        }
      }

      if (!tokenInfo.frontendRef || !tokenInfo.frontendRef[type]) {
        throw new Error("not a " + type + " capability");
      }

      return callback(tokenInfo.frontendRef[type]);
    });
  });
};
