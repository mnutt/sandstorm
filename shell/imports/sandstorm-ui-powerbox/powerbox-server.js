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

import { Meteor } from "meteor/meteor";
import { check } from "meteor/check";
import { Random } from "meteor/random";
import { hashSturdyRef } from "/imports/server/persistent";
import { powerboxTransaction, lockPowerboxSession, liveSessionSelector, requirePowerboxAccount, requirePowerboxAccess } from "/imports/server/powerbox-publication";
import { bestMatch, descriptorMatches } from "./descriptor-matching.mjs";

import Capnp from "/imports/server/capnp";

const Powerbox = Capnp.importSystem("sandstorm/powerbox.capnp");
const Grain = Capnp.importSystem("sandstorm/grain.capnp");

function encodePowerboxDescriptor(desc) {
  return Capnp.serializePacked(Powerbox.PowerboxDescriptor, desc)
              .toString("base64")
              .replace(/\+/g, "-")
              .replace(/\//g, "_");
}

Meteor.methods({
  async newFrontendRef(sessionId, frontendRefRequest) {
    // Completes a powerbox request for a frontendRef capability.
    check(sessionId, String);
    // frontendRefRequest is type-checked by frontendRefRegistry.validate(), below.

    const db = this.connection.sandstormDb;
    const frontendRefRegistry = this.connection.frontendRefRegistry;

    return newPowerboxFrontendRef(db, frontendRefRegistry, this.userId, sessionId, frontendRefRequest);
  },

  async fulfillUiViewRequest(sessionId, obsolete1, grainId, petname, roleAssignment, ownerGrainId) {
    const db = this.connection.sandstormDb;
    check(sessionId, String);
    check(grainId, String);
    check(roleAssignment, db.roleAssignmentPattern);
    check(petname, String);
    check(ownerGrainId, String);

    if (!this.userId) {
      throw new Meteor.Error(403, "Must be logged in");
    }

    return fulfillPowerboxUiView(db, this.userId, sessionId, grainId, petname, roleAssignment, ownerGrainId);
  },
});

class PowerboxOption {
  constructor(fields) {
    Object.assign(this, fields);
  }

  intersect(other) {
    // Intersect two options with the same ID. Used when combining matches from multiple tags
    // in the same descriptor. The tags are a conjunction.
    //
    // Returns true if there was any overlap, or false if there was no overlap and therefore the
    // option should be dropped.
    //
    // TODO(cleanup): How do we factor out the type-specific logic through FrontendRefRegistry?

    if (other._id != this._id) {
      throw new Error("can only merge options with the same ID");
    }

    if (other.grainId) {
      if (this.uiView && !other.uiView) delete this.uiView;
      if (this.hostedObject && !other.hostedObject) delete this.hostedObject;
      return !!(this.uiView || this.hostedObject);
    } else if ((this.frontendRef || {}).verifiedEmail) {
      // Try to hint which verifierId matched.
      if (this.frontendRef.verifiedEmail.verifierId) {
        if (other.frontendRef.verifiedEmail.verifierId) {
          return this.frontendRef.verifiedEmail.verifierId === other.frontendRef.verifiedEmail.verifierId;
        }
      } else if (other.frontendRef.verifiedEmail.verifierId) {
        // One request did not specify any verifierId, the other did, and both matched, so use
        // the verifierId.
        this.frontendRef.verifiedEmail.verifierId = other.frontendRef.verifiedEmail.verifierId;
      }

      return true;
    } else {
      // No intersection logic needed for other types.
      return true;
    }
  }

  union(other) {
    // Union two options with the same ID. Used when combining matches from multiple descriptors.
    // The descriptors are a disjunction.
    //
    // TODO(cleanup): How do we factor out the type-specific logic through FrontendRefRegistry?

    if (other._id != this._id) {
      throw new Error("can only merge options with the same ID");
    }

    if (other.grainId) {
      if (!this.uiView && other.uiView) this.uiView = other.uiView;
      if (!this.hostedObject && other.hostedObject) this.hostedObject = other.hostedObject;
    } else if ((this.frontendRef || {}).verifiedEmail) {
      // If this doesn't have a verifierId but other does, copy it over.
      if (!this.frontendRef.verifiedEmail.verifierId &&
          other.frontendRef.verifiedEmail.verifierId) {
        this.frontendRef.verifiedEmail.verifierId = other.frontendRef.verifiedEmail.verifierId;
      }
    }
  }


}

function grainOption(grainId, kind) {
  return new PowerboxOption({
    _id: "grain-" + grainId, grainId, [kind]: {},
    cardTemplate: "grainPowerboxCard", configureTemplate: "uiViewPowerboxConfiguration",
  });
}

Meteor.publish("powerboxOptions", function (requestId, descriptorList) {
  // Performs a powerbox query, returning options to present to the user in the powerbox.
  // `descriptorList` is an array of `PowerboxDescriptor`s, each individually serialized in
  // packed format and base64-encoded. The publish populates a pseudo-collection called
  // `powerboxOptions`. Each item has the following fields:
  //
  //   _id: Unique identifier string.
  //      TODO(soon): This ID string is often a human-readable name like "frontendref-ipinterface"
  //        and is only guaranteed to be unique because we currently don't allow a client to have
  //        multiple powerbox requests active at the same time. We should strengthen this uniqueness
  //        guarentee, possibly by incorporating `requestId`. Note, however, that Meteor requires `_id`
  //        to be either a string or an `ObjectID`.
  //   requestId: The value of `requestId` that was passed in when subscribing.
  //   matchQuality: "preferred" or "acceptable" ("unacceptable" options aren't returned).
  //   frontendRef: If present, selecting this option means creating a simple frontendRef. The
  //       field value should be passed back to the method `newFrontendRef` verbatim. The format
  //       of the field is the same as ApiTokens.frontendRef.
  //   grainId: If present, this option selects a grain to satisfy the request. One or both of
  //       `uiView` and `hostedObject` will be present. Mutually exclusive with `frontendRef`.
  //   uiView: If present, this option creates a UiView for a grain. The UI should allow the user
  //       to choose a role to grant. Only present when `grainId` is also present. `uiView` is an
  //       object with the fields:
  //     TODO(someday): Some sort of indication of what options the powerbox should give the user
  //         as far as which permissions to grant? Unclear if any app would ever want to specify
  //         permissions when requesting a plain UiView.
  //   hostedObject: If present, this grain advertises that it publishes capabilities that might
  //       match the query. If selected, a request session to the grain embedded should be shown
  //       embedded in the powerbox and the same request should be passed to it. Only present when
  //       `grainId` is also present. `hostedObject`, when present, is (for now) an empty object.
  //   cardTemplate: Names the client-side template to use to display this powerbox option. The
  //       template's data context will be a "card" object as returned by
  //       SandstormPowerboxRequest.filteredCardData(). Also, the template definition (in client
  //       code) may have a static method `powerboxIconSrc` which takes the card as a parameter
  //       and returns the URL of the icon to display next to the option.
  //   configureTemplate: If selecting this option should then show a further dialog, names the
  //       client-side template for that dialog.
  //   ...: Other fields may be added for consumption by the client-side template.

  check(requestId, String);
  check(descriptorList, [String]);

  const db = this.connection.sandstormDb;
  const frontendRefRegistry = this.connection.frontendRefRegistry;

  const runQuery = async () => {
    const options = await queryPowerboxOptions(db, frontendRefRegistry, this.userId, descriptorList);
    for (const option of options) this.added("powerboxOptions", option._id, { ...option, requestId });
    this.ready();
  };

  runQuery().catch(err => {
    console.error("powerboxOptions publish failed:", err);
    this.error(err);
  });
});

const matchValue = (query, offered, covers) => Capnp.matchPowerboxQuery(Buffer.from(query), Buffer.from(offered), covers);

export async function queryPowerboxOptions(db, registry, userId, descriptorList) {
  check(descriptorList, [String]);
  if (!descriptorList.length) return [];
  const queries = descriptorList.map(packed => Capnp.parse(Powerbox.PowerboxDescriptor,
      Buffer.from(packed, "base64"), { packed: true }));
  const options = new Map();
  function add(option, pair) {
    if (!pair) return;
    option.matchQuality = pair.query.quality || "acceptable";
    const prior = options.get(option._id);
    if (prior) {
      prior.union(option);
      if (option.matchQuality === "preferred") prior.matchQuality = "preferred";
    } else options.set(option._id, option);
  }

  // Drivers apply their own value constraints and may return refined options.
  const driverPairs = new Map();
  for (const query of queries) {
    const tags = query.tags || [];
    const groups = tags.length ? [tags] : registry.queryTypeIds().map(id => [{ id }]);
    for (const group of groups) {
      const selections = await Promise.all(group
          .map(tag => registry.query(db, userId, tag)));
      const rest = selections.slice(1).map(rows => new Map(rows.map(row => [row._id, row])));
      for (const row of selections[0]) {
        const option = new PowerboxOption(row);
        if (!rest.every(map => map.has(option._id) && option.intersect(map.get(option._id)))) continue;
        const list = driverPairs.get(option._id) || [];
        list.push({ query, provision: { tags: group.map(({ id }) => ({ id })) }, option });
        driverPairs.set(option._id, list);
      }
    }
  }
  for (const pairs of driverPairs.values()) {
    const best = bestMatch(pairs, matchValue);
    if (best) add(best.option, best);
  }

  if (userId) {
    const shares = await db.collections.apiTokens.find({
      "owner.user.accountId": userId, trashed: { $exists: false }, revoked: { $ne: true },
      objectId: { $exists: false }, frontendRef: { $exists: false }, suspended: { $ne: true },
    }, { fields: { grainId: 1, "owner.user.title": 1 }, sort: { lastUsed: -1 } }).fetchAsync();
    const titles = new Map();
    for (const share of shares) if (!titles.has(share.grainId)) titles.set(share.grainId, share.owner.user.title);
    const direct = queries.some(q => (q.tags || []).every(tag => tag.id === Grain.UiView.typeId));
    const grains = await db.collections.grains.find({ trashed: { $exists: false }, suspended: { $ne: true },
      $or: [{ userId }, { _id: { $in: [...titles.keys()] } }],
      ...(!direct && { "cachedViewInfo.matchRequests": { $exists: true } }),
    }, { fields: { userId: 1, title: 1, "cachedViewInfo.matchRequests": 1 } }).fetchAsync();
    for (const grain of grains) {
      const modes = { hostedObject: grain.cachedViewInfo?.matchRequests || [] };
      if (direct) {
        const title = grain.userId === userId ? grain.title : titles.get(grain._id);
        modes.uiView = [{ tags: [{ id: Grain.UiView.typeId,
          value: Capnp.serialize(Grain.UiView.PowerboxTag, { title: title || "shared grain" }) }] }];
      }
      for (const [mode, advertised] of Object.entries(modes)) {
        const pairs = [];
        for (const query of queries) for (const provision of advertised) {
          if (descriptorMatches(query, provision, matchValue)) pairs.push({ query, provision });
        }
        add(grainOption(grain._id, mode), bestMatch(pairs, matchValue));
      }
    }
  }
  return [...options.values()];
}

export async function newPowerboxFrontendRef(db, frontendRefRegistry, accountId, sessionId, frontendRefRequest) {
  const session = await db.collections.sessions.findOneAsync(
      { _id: sessionId, userId: accountId || { $exists: false } });
  if (!session) {
    throw new Meteor.Error(403, "Invalid session ID");
  }

  let { descriptor, requirements, frontendRef } =
      await frontendRefRegistry.validate(db, session, frontendRefRequest);
  descriptor = encodePowerboxDescriptor(descriptor);

  const grainId = session.grainId;
  const apiTokenOwner = {
    clientPowerboxRequest: {
      grainId: grainId,
      sessionId: session._id,
    },
  };

  const cap = await frontendRefRegistry.create(db, frontendRef, requirements);
  let sturdyRef;
  try {
    sturdyRef = (await cap.save(apiTokenOwner)).sturdyRef.toString();
  } finally {
    cap.close();
  }
  return { sturdyRef, descriptor };
}

export async function fulfillPowerboxUiView(db, accountId, sessionId, grainId, petname, roleAssignment, ownerGrainId) {
  const token = Random.secret();
  const title = await powerboxTransaction(async tx => {
    await requirePowerboxAccount(db, accountId, tx);
    const session = await lockPowerboxSession(db, { ...liveSessionSelector(sessionId), userId: accountId }, tx);
    if (session.grainId !== ownerGrainId) throw new Meteor.Error(403, "Incorrect receiving grain.");
    await requirePowerboxAccess(db, session.hashedToken ? { token: { _id: session.hashedToken, grainId: session.grainId } } :
        { grain: { _id: session.grainId, accountId } }, tx);
    await requirePowerboxAccess(db, { grain: { _id: grainId, accountId } }, tx);
    const grant = { _id: hashSturdyRef(token), grainId, accountId, roleAssignment, petname, created: new Date(),
      expires: null, owner: { clientPowerboxRequest: { grainId: session.grainId, sessionId } } };
    await db.collections.apiTokens.rawCollection().insertOne(grant, { session: tx });
    const grain = await db.collections.grains.rawCollection().findOne({ _id: grainId },
        { session: tx, projection: { userId: 1, title: 1 } });
    if (!grain) throw new Meteor.Error(403, "Grain access ended.");
    if (grain.userId === accountId) return grain.title;
    const share = await db.collections.apiTokens.rawCollection().findOne({ grainId, "owner.user.accountId": accountId },
        { session: tx, sort: { lastUsed: -1 }, projection: { "owner.user.title": 1 } });
    return share?.owner.user.title || "shared grain";
  });
  const descriptor = encodePowerboxDescriptor({
    tags: [
      { id: Grain.UiView.typeId,
        value: Capnp.serialize(Grain.UiView.PowerboxTag, { title }),
      },
    ],
  });

  return { sturdyRef: token, descriptor };
}
