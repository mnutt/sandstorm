// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

export async function reportGrainSize(db, grainId, bytes) {
  bytes = parseInt(bytes);  // int64s are stringified but precision isn't critical here

  const result = await db.collections.grains.rawCollection().findOneAndUpdate(
      { _id: grainId },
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
  if (await db.isQuotaEnabledAsync() && ("size" in grain)) {
    // Update the user record, too. Note that we periodically recompute the user's storage usage
    // from scratch as well, so this doesn't have to be perfectly reliable.
    const diff = bytes - (grain.size || 0);
    await db.collections.users.updateAsync(grain.userId, { $inc: { storageUsage: diff } });
  }
}

// Remember the identities the app knows, without granting access to a copy.
export async function collectGrainUsers(db, grain) {
  const records = [...(grain.oldUsers || [])];

  const users = new Map();
  const apiTokens = await db.collections.apiTokens
      .find({ grainId: grain._id, "owner.user.identityId": { $exists: true } }).fetchAsync();
  apiTokens.forEach((token) => {
    const user = token.owner.user;
    users.set(user.accountId, user.identityId);
  });

  const accounts = await db.collections.users.find({ _id: { $in: [...users.keys()] } }).fetchAsync();
  accounts.forEach((account) => {
    const credentialIds = account.loginCredentials.map((credential) => credential.id);

    records.push({
      identityId: users.get(account._id),
      credentialIds,
      profile: {
        displayName: { defaultText: account.profile.name },
        preferredHandle: account.profile.handle,
        pronouns: account.profile.pronoun,
      }
    });
  });

  return records;
}
