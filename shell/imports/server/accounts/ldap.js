import { directoryIdentity, lookupDirectory } from "./ldap/directory.mjs";

import { EJSON } from "meteor/ejson";
import { MongoInternals } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";

const directoryKeys = ["ldap", "ldapUrl", "ldapNamespace", "ldapBase", "ldapSearchUsername",
  "ldapFilter", "ldapSearchBindDn", "ldapSearchBindPassword", "ldapCaCert", "ldapNameField",
  "ldapEmailField", "quotaLdapAttribute", "quotaLdapEnabled", "quotaEnabled"];

export async function readDirectory(db, session) {
  const rows = await db.collections.settings.rawCollection().find({ _id: { $in: directoryKeys } },
      { session, projection: { value: 1, ldapConfigGeneration: 1 } }).toArray();
  const values = Object.fromEntries(rows.filter(row => "value" in row).map(row => [row._id, row.value]));
  values.generation = rows.find(row => row._id === "ldap")?.ldapConfigGeneration || 0;
  return values;
}

export async function writeDirectorySetting(db, key, value) {
  if (!directoryKeys.includes(key)) return false;
  await writeDirectorySettings(db, { [key]: value });
  return true;
}

export async function writeDirectorySettings(db, fields) {
  const settings = db.collections.settings.rawCollection();
  const client = MongoInternals.defaultRemoteCollectionDriver().mongo.client;
  await client.withSession(session => session.withTransaction(async () => {
    const updates = { ...fields };
    if (("ldapUrl" in updates || "ldapBase" in updates) && !updates.ldapNamespace) {
      const previous = await readDirectory(db, session);
      const source = previous.ldapUrl ? previous : updates;
      if (source.ldapUrl) updates.ldapNamespace = directoryIdentity(source, "").namespace;
    }
    for (const [key, value] of Object.entries(updates)) {
      const update = { $set: { value } };
      if (key === "ldap" && value) update.$unset = { automaticallyReset: 1 };
      await settings.updateOne({ _id: key }, update, { upsert: true, session });
    }
    await settings.updateOne({ _id: "ldap" }, { $inc: { ldapConfigGeneration: 1 } }, { upsert: true, session });
  }));
}

function LDAP() {}

LDAP.prototype.ldapCheck = async function (db, options, config) {
  config = config || await readDirectory(db);
  return lookupDirectory(options, config);
};

LDAP.prototype.updateUserQuota = async function (db, user) {
  const fallback = {
    storage: user.cachedStorageQuota || 0,
    grains: Infinity,
    compute: Infinity,
  };

  const directory = await readDirectory(db);
  if (!directory.quotaLdapAttribute) return fallback;

  const verifiedPrimary = () => db.getPrimaryEmail(user._id, { verifiedOnly: true });
  const email = await verifiedPrimary();
  if (!email) return fallback;

  let ldapUser;
  try {
    ldapUser = await this.ldapCheck(db, { searchUsername: email, searchUsernameField: "mail" }, directory);
  } catch (err) {
    console.error("Error looking up quota from LDAP:", err);
    return fallback;
  }

  if (!ldapUser || ldapUser.error || !ldapUser.searchResults) return fallback;

  const quota = ldapUser.searchResults[directory.quotaLdapAttribute];
  if (typeof quota !== "string" || !quota.trim()) return fallback;
  const newStorageQuota = Number(quota);
  if (Number.isNaN(newStorageQuota)) return fallback;

  // Publish against the same account and credentials that establish the primary address.
  // LDAP stays outside the retryable transaction.
  const users = db.collections.users.rawCollection();
  const client = MongoInternals.defaultRemoteCollectionDriver().mongo.client;
  return client.withSession(session => session.withTransaction(async () => {
    const account = await users.findOne({ _id: user._id }, { session, projection: {
      primaryEmail: 1, loginCredentials: 1, nonloginCredentials: 1, cachedStorageQuota: 1,
    } });
    if (!account) return fallback;
    await db.collections.settings.rawCollection().updateOne({ _id: "ldap" },
        { $inc: { rustShellRevision: 1 } }, { upsert: true, session });
    if (!EJSON.equals(directory, await readDirectory(db, session))) {
      return { ...fallback, storage: account.cachedStorageQuota || 0 };
    }
    const ids = SandstormDb.getUserCredentialIds(account);
    const selector = { _id: { $in: ids }, loginCredentials: { $exists: false }, type: { $ne: "account" } };
    const credentials = await users.find(selector, { session, projection: {
      unverifiedEmail: 1, "services.google.email": 1, "services.google.verified_email": 1,
      "services.oidc.email": 1, "services.oidc.email_verified": 1, "services.email.email": 1,
      "services.github.emails": 1, "services.ldap.rawAttrs": 1, "services.saml.email": 1,
    } }).toArray();
    const addresses = SandstormDb.getUserEmailsFromCredentials(account, credentials, directory.ldapEmailField || "mail");
    if (!addresses.some(row => row.primary && row.verified && row.email === email)) {
      return { ...fallback, storage: account.cachedStorageQuota || 0 };
    }
    await users.updateMany(selector, { $inc: { rustShellWriteRevision: 1 } }, { session });
    await users.updateOne({ _id: account._id }, {
      $set: { cachedStorageQuota: newStorageQuota }, $inc: { rustShellWriteRevision: 1 },
    }, { session });
    return { ...fallback, storage: newStorageQuota };
  }, { readConcern: { level: "snapshot" } }));
};

export { LDAP };
