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
import { unique } from "/imports/shared/collection-utils";

import { SandstormPermissions } from "/imports/sandstorm-permissions/permissions";
import Capnp from "/imports/server/capnp";
import { hostedQuality, selectedQueries } from "./matching.js";

const Powerbox = Capnp.importSystem("sandstorm/powerbox.capnp");
const Grain = Capnp.importSystem("sandstorm/grain.capnp");

function encodePowerboxDescriptor(desc) {
  return Capnp.serializePacked(Powerbox.PowerboxDescriptor, desc)
              .toString("base64")
              .replace(/\+/g, "-")
              .replace(/\//g, "_");
}

const resolveAccountIdForPowerbox = async (userId) => {
  if (!userId) return userId;

  const account = await Meteor.users.findOneAsync({
    type: "account",
    $or: [
      { "loginCredentials.id": userId },
      { "nonloginCredentials.id": userId },
    ],
  }, { fields: { _id: 1 } });

  return account ? account._id : userId;
};

Meteor.methods({
  async newFrontendRef(sessionId, frontendRefRequest) {
    // Completes a powerbox request for a frontendRef capability.
    check(sessionId, String);
    // frontendRefRequest is type-checked by frontendRefRegistry.validate(), below.

    const db = this.connection.sandstormDb;
    const frontendRefRegistry = this.connection.frontendRefRegistry;

    const session = await db.collections.sessions.findOneAsync(
        { _id: sessionId, userId: this.userId || { $exists: false } });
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

    const provider = {
      accountId: await resolveAccountIdForPowerbox(this.userId),
    };

    const title = await db.userGrainTitle(grainId, this.userId);

    const descriptor = encodePowerboxDescriptor({
      tags: [
        { id: Grain.UiView.typeId,
          value: Capnp.serialize(Grain.UiView.PowerboxTag, { title }),
        },
      ],
    });

    const owner = {
      clientPowerboxRequest: {
        grainId: ownerGrainId,
        sessionId: sessionId,
      },
    };

    const result = await SandstormPermissions.createNewApiToken(
        db, provider, grainId, petname, roleAssignment, owner);

    return {
      sturdyRef: result.token,
      descriptor,
    };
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
          // Can't match multiple verifiers at once.
          return false;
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

function registerUiViewQueryHandler(frontendRefRegistry) {
  // TODO(cleanup): Maybe this belongs in a different file? But where?

  frontendRefRegistry.register({
    typeId: Grain.UiView.typeId,

    async query(db, userId, _value) {
      if (!userId) return [];

      // TODO(someday): Allow `value` to specify app IDs to filter for.

      const sharedGrainTokens = await db.userApiTokens(userId).fetchAsync();
      const ownedGrains = await db.userGrains(userId).fetchAsync();
      const sharedGrainIds = sharedGrainTokens.map(token => token.grainId);
      const ownedGrainIds = ownedGrains.map(grain => grain._id);

      return unique(sharedGrainIds.concat(ownedGrainIds)).map(grainId => {
        return new PowerboxOption({
          _id: "grain-" + grainId,
          grainId: grainId,
          uiView: {},
          cardTemplate: "grainPowerboxCard",
          configureTemplate: "uiViewPowerboxConfiguration",
        });
      });
    },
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
    const queries = descriptorList.map(encoded => Capnp.parse(
        Powerbox.PowerboxDescriptor, Buffer.from(encoded, "base64"), { packed: true }));
    const matches = new Map();
    function addOption(option, quality) {
      const existing = matches.get(option._id);
      if (existing) {
        existing.union(option);
        if (quality === "preferred") existing.matchQuality = quality;
      } else {
        option.matchQuality = quality;
        matches.set(option._id, option);
      }
    }

    // Frontend handlers return concrete options per tag. Intersect within a
    // descriptor, then resolve specificity separately for each option.
    const results = await Promise.all(queries.map(async query => {
      const perTag = await Promise.all((query.tags || []).map(async tag => {
        const options = await frontendRefRegistry.query(db, this.userId, tag);
        return new Map(options.map(option => [option._id, new PowerboxOption(option)]));
      }));
      const [first = new Map(), ...rest] = perTag;
      for (const [id, option] of first) {
        if (!rest.every(tags => tags.has(id) && option.intersect(tags.get(id)))) first.delete(id);
      }
      return first;
    }));
    const byId = new Map();
    results.forEach((options, index) => {
      for (const [id, option] of options) {
        if (!byId.has(id)) byId.set(id, new Map());
        byId.get(id).set(queries[index], option);
      }
    });
    for (const options of byId.values()) {
      for (const query of selectedQueries([...options.keys()])) {
        addOption(options.get(query), query.quality || "acceptable");
      }
    }

    // Keep hosted objects separate from UiView options on the same grain.
    // A query with no tags can match any advertised provision.
    if (this.userId && queries.length) {
      const shared = await db.userApiTokens(this.userId).fetchAsync();
      const filter = {
        $or: [{ userId: this.userId }, { _id: { $in: shared.map(token => token.grainId) } }],
      };
      if (queries.some(query => !query.tags?.length)) {
        filter["cachedViewInfo.matchRequests.0"] = { $exists: true };
      } else {
        filter["cachedViewInfo.matchRequests.tags.id"] = {
          $in: unique(queries.flatMap(query => query.tags.map(tag => tag.id))),
        };
      }
      const grains = await db.collections.grains.find(
          filter, { fields: { "cachedViewInfo.matchRequests": 1 } }).fetchAsync();
      for (const grain of grains) {
        const quality = hostedQuality(queries, grain.cachedViewInfo.matchRequests,
            Capnp.matchPowerboxQuery);
        if (quality) {
          addOption(new PowerboxOption({
            _id: "grain-" + grain._id,
            grainId: grain._id,
            hostedObject: {},
            cardTemplate: "grainPowerboxCard",
            configureTemplate: "uiViewPowerboxConfiguration",
          }), quality);
        }
      }
    }

    for (const [id, option] of matches) {
      option.requestId = requestId;
      this.added("powerboxOptions", id, option);
    }

    // TODO(someday): Make reactive? Seems annoying.

    this.ready();
  };

  runQuery().catch(err => {
    console.error("powerboxOptions publish failed:", err);
    this.error(err);
  });
});

globalThis.SandstormPowerbox = { registerUiViewQueryHandler };
