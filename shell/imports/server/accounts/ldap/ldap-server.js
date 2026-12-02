import { EJSON } from "meteor/ejson";
import { LDAP, readDirectory } from "/imports/server/accounts/ldap";

import { Meteor } from "meteor/meteor";
import { MongoInternals } from "meteor/mongo";
import { check } from "meteor/check";
import { Accounts } from "meteor/accounts-base";

// Register login handler with Meteor
Accounts.registerLoginHandler("ldap", async function (loginRequest) {
  // If 'ldap' isn't set in loginRequest object,
  // then this isn't the proper handler (return undefined)
  if (!loginRequest.ldap) {
    return undefined;
  }

  if (!Accounts.loginServices.ldap.isEnabled()) {
    throw new Meteor.Error(403, "LDAP service is disabled.");
  }

  check(loginRequest, {
    ldap: true,
    username: String,
    ldapPass: String,
  });

  // Instantiate LDAP
  let ldapObj = new LDAP();

  // Call ldapCheck and get response
  const db = this.connection.sandstormDb;
  const directory = await readDirectory(db);
  const ldapResponse = await ldapObj.ldapCheck(db, loginRequest, directory);

  if (ldapResponse.error) {
    return {
      userId: null,
      error: ldapResponse.error,
    };
  }  else if (ldapResponse.emptySearch) {
    return {
      userId: null,
      error: new Meteor.Error(403, "User not found in LDAP"),
    };
  }  else {
    const client = MongoInternals.defaultRemoteCollectionDriver().mongo.client;
    return client.withSession(session => session.withTransaction(async () => {
      const enabled = await db.collections.settings.rawCollection().updateOne({ _id: "ldap", value: true },
          { $inc: { rustShellRevision: 1 } }, { session });
      if (!enabled.matchedCount || !EJSON.equals(directory, await readDirectory(db, session))) {
        throw new Meteor.Error(403, "LDAP configuration changed. Sign in again.");
      }
      const users = Meteor.users.rawCollection();
      if (await users.findOne({ type: "credential", "services.ldap.id": ldapResponse.dn },
          { session, projection: { _id: 1 } })) {
        throw new Meteor.Error(403, "Ask your administrator to assign the existing LDAP credential to its directory.");
      }
      const service = { ...ldapResponse.identity, username: loginRequest.username, rawAttrs: ldapResponse.searchResults };
      const existing = await users.findOneAndUpdate({ type: "credential", "services.ldap.id": service.id },
          { $set: { "services.ldap": service }, $inc: { rustShellWriteRevision: 1 } },
          { session, projection: { _id: 1 }, returnDocument: "after" });
      if (existing) return { type: "ldap", userId: existing._id };
      // Meteor's external-service helper does not accept a Mongo session. Run
      // the installation's credential creation hooks before the guarded insert.
      const credential = await Accounts._onCreateUserHook({}, { createdAt: new Date(), services: { ldap: service } });
      for (const validate of Accounts._validateNewUserHooks) {
        if (!await validate(credential)) throw new Meteor.Error(403, "User validation failed.");
      }
      await users.insertOne(credential, { session });
      return { type: "ldap", userId: credential._id };
    }, { readConcern: { level: "snapshot" } }));
  }

});

Meteor.methods({
  async updateQuota() {
    const account = await Meteor.users.findOneAsync({ _id: this.userId });
    return await this.connection.sandstormDb.updateUserQuota(account);
    // This is a no-op if settings aren't enabled
  },
});
