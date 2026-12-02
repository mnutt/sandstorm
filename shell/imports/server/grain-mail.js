import { Meteor } from "meteor/meteor";
import { MongoInternals } from "meteor/mongo";
import { SandstormDb } from "/imports/sandstorm-db/db";

const denied = () => new Meteor.Error(403, "Grain mail authority ended.");

export async function admitGrainMail(db, context, publicId, ownerSender) {
  const origin = context.mailOrigin;
  if (!origin) throw denied();
  const { client } = MongoInternals.defaultRemoteCollectionDriver().mongo;
  await client.withSession(tx => tx.withTransaction(async () => {
    let deadline = origin.deadline || Infinity;
    const owner = origin.mailbox ? origin.mailbox.owner : origin.owner;
    const grain = await db.collections.grains.rawCollection().findOne({
      _id: context.grainId, userId: owner, publicId, trashed: { $exists: false }, suspended: { $ne: true },
    }, { session: tx, projection: { _id: 1 } });
    if (!grain) throw denied();
    if (origin.mailbox) {
      if (origin.mailbox.publicId !== publicId) throw denied();
    } else {
      if (origin.observer.invalidated) throw denied();
      if (origin.session) {
        const original = origin.session;
        const session = await db.collections.sessions.rawCollection().findOne({
          _id: original._id, grainId: context.grainId, userId: original.userId ?? null,
          identityId: original.identityId ?? null, hashedToken: original.hashedToken ?? null,
          denied: { $exists: false }, rustPowerboxClosing: { $ne: true },
          $or: [{ rustShellLeaseExpires: { $exists: false } }, { rustShellLeaseExpires: { $gt: Date.now() } }],
        }, { session: tx, projection: { rustShellLeaseExpires: 1 } });
        if (!session) throw denied();
        deadline = Math.min(deadline, session.rustShellLeaseExpires ?? Infinity);
      }
      if (origin.webkeySelector) {
        const token = await db.collections.apiTokens.rawCollection().findOne(origin.webkeySelector,
            { session: tx, projection: { expires: 1, expiresIfUnused: 1 } });
        if (!token) throw denied();
        deadline = Math.min(deadline, token.expires ?? Infinity, token.expiresIfUnused ?? Infinity);
      }
      if (context.accountId) {
        const account = await db.collections.users.rawCollection().findOne(
            { _id: context.accountId, suspended: { $exists: false } }, { session: tx, projection: { _id: 1 } });
        if (!account) throw denied();
      } else {
        const policy = await db.collections.settings.rawCollection().findOne({ _id: "organizationSettings" },
            { session: tx, projection: { "value.disallowGuests": 1 } });
        if (policy?.value?.disallowGuests) throw denied();
      }
      deadline = Math.min(deadline, await origin.recheck(tx));
    }
    if (ownerSender !== undefined) {
      const users = db.collections.users.rawCollection();
      const account = await users.findOne({ _id: owner }, { session: tx,
        projection: { loginCredentials: 1, nonloginCredentials: 1, primaryEmail: 1 } });
      if (!account) throw denied();
      const credentials = await users.find({ _id: { $in: SandstormDb.getUserCredentialIds(account) } },
          { session: tx, projection: { "services.google.email": 1, "services.google.verified_email": 1,
            "services.oidc.email": 1, "services.oidc.email_verified": 1, "services.email.email": 1,
            "services.github.emails": 1, "services.ldap.rawAttrs": 1, "services.saml.email": 1 } }).toArray();
      const ldap = await db.collections.settings.rawCollection().findOne({ _id: "ldapEmailField" }, { session: tx });
      const verified = SandstormDb.getUserEmailsFromCredentials(account, credentials, ldap?.value ?? "mail");
      if (!verified.some(e => e.primary && e.verified && e.email === ownerSender)) {
        throw new Meteor.Error(403, "FROM header must use the grain or verified primary owner address.");
      }
    }
    if (origin.observer?.invalidated) throw denied();
    await db.incrementDailySentMailCount(owner, tx, deadline);
    if (origin.observer?.invalidated) throw denied();
  }, { readConcern: { level: "snapshot" }, readPreference: "primary" }));
}
