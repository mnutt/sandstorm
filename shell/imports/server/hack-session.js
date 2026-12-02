import { redeemPowerboxWebkey } from "/imports/server/powerbox-webkey";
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

import Http from "http";
import Https from "https";
import Url from "url";

import { Meteor } from "meteor/meteor";
import { Match, check } from "meteor/check";
import { deepEqual, findWhere } from "/imports/shared/collection-utils";
import { Random } from "meteor/random";

import { hashSturdyRef, checkRequirements, uiViewUserOwner } from "/imports/server/persistent";
import { powerboxTransaction, lockPowerboxSession, liveSessionSelector, requirePowerboxAccount, grantAuthority } from "/imports/server/powerbox-publication";
import { inMeteor } from "/imports/server/async-helpers";
import { ssrfSafeLookup } from "/imports/server/networking";
import Capnp from "/imports/server/capnp";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";

const HackSessionContext = Capnp.importSystem("sandstorm/hack-session.capnp").HackSessionContext;
const SystemPersistent = Capnp.importSystem("sandstorm/supervisor.capnp").SystemPersistent;
const Grain = Capnp.importSystem("sandstorm/grain.capnp");
const Powerbox = Capnp.importSystem("sandstorm/powerbox.capnp");


const ROOT_URL = Url.parse(process.env.ROOT_URL);
const HOSTNAME = ROOT_URL.hostname;

// Restore only a token sealed for this session. The core validates its owner,
// ancestors and stored requirements, and carries the new requirement into saves.
export function restorePowerboxClaim(db, session, token, permissions) {
  const held = { grainId: session.grainId, permissions: permissions || [] };
  if (session.hashedToken) {
    held.tokenId = session.hashedToken;
  } else if (session.identityId && session.userId) {
    held.accountId = session.userId;
  } else {
    throw new Error("Powerbox claims require a session with an identity or sharing token.");
  }
  return globalThis.restoreInternal(db, token,
      { clientPowerboxRequest: Match.ObjectIncluding({ sessionId: session._id }) },
      [{ permissionsHeld: held }]);
}

class SessionContextImpl {
  constructor(grainId, sessionId, accountId, tabId) {
    this.grainId = grainId;
    this.sessionId = sessionId;
    this.accountId = accountId;
    this.tabId = tabId;
  }

  claimRequest(sturdyRef, requiredPermissions) {
    return inMeteor(async () => {
      if (!this.sessionId) throw new Error("API sessions can't use powerbox");

      const session = await globalDb.collections.sessions.findOneAsync({ _id: this.sessionId });
      if (!session) {
        throw new Error("no such session");
      }

      return restorePowerboxClaim(globalDb, session, sturdyRef, requiredPermissions);
    });
  }

  _offerOrFulfill(isFulfill, cap, requiredPermissions, descriptor, displayInfo) {
    return inMeteor(async () => {
      if (!this.sessionId) throw new Error("API sessions can't use powerbox");

      const session = await globalDb.collections.sessions.findOneAsync({ _id: this.sessionId });

      if (!session) throw new Meteor.Error(403, "Powerbox session ended.");
      if (!session.identityId && !session.hashedToken) {
        throw new Error("Session has neither an identityId nor a hashedToken.");
      }

      if (isFulfill && !session.powerboxRequest) {
        // Not a request session, so treat fulfillRequest() same as offer().
        isFulfill = false;
      }

      const castedCap = cap.castAs(SystemPersistent);
      let apiTokenOwner = { clientPowerboxOffer: { sessionId: this.sessionId, }, };
      const isUiView = descriptor && descriptor.tags && descriptor.tags.length === 1 &&
          descriptor.tags[0] && descriptor.tags[0].id &&
          descriptor.tags[0].id === Grain.UiView.typeId;
      if (isUiView) {
        let tagValue = {};
        if (descriptor.tags[0].value) {
          tagValue = Capnp.parse(Grain.UiView.PowerboxTag, descriptor.tags[0].value);
        }

        if (!tagValue.title) {
          throw new Error("No value provided for UiView.PowerboxTag.title.");
        }

        if (session.identityId) {
          apiTokenOwner = {
            user: {
              accountId: this.accountId,
              title: tagValue.title,
            },
          };
        }
      }

      if (isFulfill) {
        // The capability will pass directly to the requesting grain.
        apiTokenOwner = {
          clientPowerboxRequest: {
            sessionId: session.powerboxRequest.requestingSession,
          },
        };
      }

      // TODO(soon): This will eventually use SystemPersistent.addRequirements when membranes
      // are fully implemented for supervisors.
      const permissionsHeld = {
        grainId: this.grainId,
        permissions: requiredPermissions,
      };

      // Note that if both hashedToken and identityId are present, this indicates that the session
      // is authorized by a token which the user has NOT redeemed. Thus the identity does not
      // directly have access to the grain; the token does. (This is the case in particular for
      // standalone domains.) So clearly we want our requirement to be based on the token, not the
      // identity.
      if (session.hashedToken) {
        permissionsHeld.tokenId = session.hashedToken;
      } else if (session.identityId) {
        permissionsHeld.accountId = session.userId;
      } else {
        throw new Error("Cannot offer to anonymous session that does not have a token.");
      }

      const requirement = { permissionsHeld };

      await checkRequirements(globalDb, [requirement]);

      const stage = { clientPowerboxOffer: { sessionId: Random.secret() } };
      let sturdyRef;
      try {
        sturdyRef = (await castedCap.save(stage)).sturdyRef;
      } finally {
        castedCap.close();
      }
      const tokens = globalDb.collections.apiTokens.rawCollection();
      const staged = { _id: hashSturdyRef(sturdyRef), owner: stage };
      try {
        const token = await tokens.findOne(staged);
        if (!token) throw new Meteor.Error(403, "Capability save did not create the expected grant.");
        if (apiTokenOwner.user) {
          apiTokenOwner.user = await uiViewUserOwner(globalDb, token, apiTokenOwner.user);
        }
        await powerboxTransaction(async tx => {
          const row = await lockPowerboxSession(globalDb, {
            ...liveSessionSelector(this.sessionId), grainId: session.grainId, userId: session.userId ?? null,
            identityId: session.identityId ?? null, hashedToken: session.hashedToken ?? null,
            ...(isFulfill ? { "powerboxRequest.requestingSession": session.powerboxRequest.requestingSession,
              "powerboxView.fulfill": { $exists: false } } : {}),
          }, tx);
          if (isFulfill) {
            const requester = await lockPowerboxSession(globalDb,
                { ...liveSessionSelector(session.powerboxRequest.requestingSession), userId: session.userId ?? null }, tx);
            apiTokenOwner.clientPowerboxRequest.grainId = requester.grainId;
          }
          await checkRequirements(globalDb, [{ tokenValid: staged._id }, requirement], tx);
          if (apiTokenOwner.user) await requirePowerboxAccount(globalDb, this.accountId, tx);
          const grant = await tokens.findOneAndUpdate(staged,
              { $set: { owner: apiTokenOwner }, $push: { requirements: requirement } },
              { session: tx, returnDocument: "after", includeResultMetadata: false });
          if (!grant) throw new Meteor.Error(403, "Powerbox grant ended.");
          let powerboxView;
          if (isFulfill) {
            powerboxView = { fulfill: { token: sturdyRef.toString(),
              descriptor: Capnp.serializePacked(Powerbox.PowerboxDescriptor, descriptor).toString("base64") } };
          } else if (apiTokenOwner.user) {
            let id = grant._id;
            const prior = tokens.find({ _id: { $ne: id }, grainId: grant.grainId,
              "owner.user.accountId": this.accountId, accountId: grant.accountId, parentToken: grant.parentToken ?? null },
                { session: tx });
            for await (const other of prior) {
              if (deepEqual(grantAuthority(grant, true), grantAuthority(other, true))) {
                await tokens.deleteOne({ _id: id }, { session: tx });
                id = other._id;
                break;
              }
            }
            powerboxView = { offer: { uiView: { tokenId: id } } };
          } else {
            const offer = { token: sturdyRef.toString() };
            powerboxView = { offer: isUiView ? { uiView: offer } : offer };
          }
          await globalDb.collections.sessions.rawCollection().updateOne({ _id: row._id },
              { $set: { powerboxView } }, { session: tx });
        });
      } finally {
        // An interrupted RPC before this point leaves only a short-lived staging owner.
        await tokens.deleteOne(staged);
      }

    });
  }

  offer(cap, requiredPermissions, descriptor, displayInfo) {
    return this._offerOrFulfill(false, cap, requiredPermissions, descriptor, displayInfo);
  }

  fulfillRequest(cap, requiredPermissions, descriptor, displayInfo) {
    return this._offerOrFulfill(true, cap, requiredPermissions, descriptor, displayInfo);
  }

  activity(event) {
    return inMeteor(() => {
      return globalThis.logActivity(this.grainId, this.accountId || "anonymous", event);
    });
  }
}

Meteor.methods({
  async finishPowerboxRequest(sessionId, webkeyUrl, saveLabel, obsolete, grainId) {
    check(sessionId, String);
    check(webkeyUrl, String);
    check(saveLabel, Match.Any);  // Obsolete; older clients also send LocalizedText.
    check(grainId, String);

    const db = this.connection.sandstormDb;

    const userId = Meteor.userId();
    if (!userId) {
      throw new Meteor.Error(403, "Not logged in.");
    }

    // saveLabel and grainId are obsolete: claimRequest establishes the permanent
    // owner, and the temporary owner must come from the authenticated session.
    return redeemPowerboxWebkey(db, userId, sessionId, webkeyUrl);
  },

  async finishPowerboxOffer(sessionId) {
    check(sessionId, String);

    await globalDb.collections.sessions.updateAsync({ _id: sessionId }, { $unset: { powerboxView: null } });
  },

  async getViewInfoForApiToken(apiTokenId) {
    check(apiTokenId, String);
    const token = await globalDb.collections.apiTokens.findOneAsync(apiTokenId);
    if (!token) {
      throw new Meteor.Error(400, "No such token.");
    }

    const grain = await globalDb.collections.grains.findOneAsync(token.grainId);
    if (!grain) {
      throw new Meteor.Error(500, "No grain found for token.");
    }

    return grain.cachedViewInfo;
  },
});

class HackSessionContextImpl extends SessionContextImpl {
  constructor(grainId, sessionId, accountId, tabId, mailOrigin) {
    super(grainId, sessionId, accountId, tabId);
    this.mailOrigin = mailOrigin;
  }

  async _getPublicId() {
    // Get the grain's public ID, assigning a new one if it doesn't yet have one.
    //
    // Must be called in a Meteor context.

    while (!this.publicId) {
      // We haven't looked up the public ID yet.
      const grain = await globalDb.collections.grains.findOneAsync(this.grainId, { fields: { publicId: 1 } });
      if (!grain) throw new Error("Grain does not exist.");

      if (grain.publicId) {
        this.publicId = grain.publicId;
      } else {
        // The grain doesn't have a public ID yet. Generate one.
        const candidate = generateRandomHostname(20);

        if (await globalDb.collections.grains.findOneAsync({ publicId: candidate })) {
          // This should never ever happen.
          console.error("CRITICAL PROBLEM: Public ID collision. " +
                        "CSPRNG is bad or has insufficient entropy.");
          continue;
        }

        // Carefully perform an update that becomes a no-op if anyone else has assigned a public ID
        // simultaneously.
        if (await globalDb.collections.grains.updateAsync(
            { _id: this.grainId, publicId: { $exists: false } },
            { $set: { publicId: candidate } }) > 0) {
          // We won the race.
          this.publicId = candidate;
        }
      }
    }

    return this.publicId;
  }

  async _getAddress() {
    // Get the grain's outgoing e-mail address.
    //
    // Must be called in a Meteor context.

    return (await this._getPublicId()) + "@" + HOSTNAME;
  }

  async _getUserAddress() {
    // Get the user's e-mail address.
    //
    // Must be called in a Meteor context.

    const grain = await globalDb.collections.grains.findOneAsync(this.grainId, { fields: { userId: 1 } });

    const user = await Meteor.users.findOneAsync({_id: grain.userId});

    const email = findWhere(await SandstormDb.getUserEmailsAsync(user), { primary: true });

    const result = {};
    if (email) {
      result.address = email.email;
    }

    if (user.profile.name) {
      result.name = user.profile.name;
    }

    return result;
  }

  send(email) {
    return globalThis.hackSendEmail(this, email);
  }

  getPublicId() {
    return inMeteor((async function () {
      const result = {};

      result.publicId = await this._getPublicId();
      result.hostname = HOSTNAME;
      result.autoUrl = ROOT_URL.protocol + "//" + makeWildcardHost(result.publicId);

      const grain = await globalDb.collections.grains
          .findOneAsync(this.grainId, { fields: { userId: 1 } });
      const user = await Meteor.users.findOneAsync(grain.userId);
      result.isDemoUser = user.expires ? true : false;

      return result;
    }).bind(this));
  }

  getUserAddress() {
    return inMeteor((async function () {
      return await this._getUserAddress();
    }).bind(this));
  }

  obsoleteHttpGet(_url) {
    throw new Error("httpGet() has been removed. Use the powerbox instead.");
  }

  obsoleteGenerateApiToken(_petname, _userInfo, _expires) {
    throw new Error("generateApiToken() has been removed. Use offer templates instead.");
  }

  obsoleteListApiTokens() {
    throw new Error("listApiTokens() has been removed. Use offer templates instead.");
  }

  obsoleteRevokeApiToken(_tokenId) {
    throw new Error("revokeApiToken() has been removed. Use offer templates instead.");
  }

  obsoleteGetUiViewForEndpoint(_url) {
    throw new Error("getUiViewForEndpoint() has been removed. Use the powerbox instead.");
  }
}

export const makeHackSessionContext = (grainId, sessionId, accountId, tabId, mailOrigin) => {
  // TODO(security): Ensure that the session context is revoked if the session is revoked.
  return new Capnp.Capability(new HackSessionContextImpl(grainId, sessionId, accountId, tabId, mailOrigin),
                              HackSessionContext);
};

const HOSTNAME_CHARS = "abcdefghijklmnopqrstuvwxyz0123456789";

const generateRandomHostname = (length) => {
  // Generate a random unique name suitable for use in a hostname.

  const digits = [];
  for (let i = 0; i < length; i++) {
    digits[i] = Random.choice(HOSTNAME_CHARS);
  }

  return digits.join("");
};
