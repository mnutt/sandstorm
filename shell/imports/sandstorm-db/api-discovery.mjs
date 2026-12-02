import { createHash } from "crypto";

const discoveryHash = id => createHash("sha256").update(id).digest("base64");

export async function insertDiscovery(client, tokens, hosts, token, host) {
  await client.withSession(session => session.withTransaction(async () => {
    await tokens.insertOne(token, { session });
    await hosts.insertOne(host, { session });
  }));
}

export async function removeApiTokens(client, db, query, saveOldUsers) {
  const tokens = db.collection("apiTokens");
  const hosts = db.collection("apiHosts");
  let after;
  do {
    after = await client.withSession(session => session.withTransaction(async () => {
      const filter = after === undefined ? query : { $and: [query, { _id: { $gt: after } }] };
      const rows = await tokens.find(filter, { session, projection: {
        _id: 1, hasApiHost: 1, ...(saveOldUsers ? { grainId: 1, "owner.user": 1 } : {}),
      } }).sort({ _id: 1 }).limit(250).toArray();
      if (!rows.length) return;
      if (saveOldUsers) await rememberIdentities(db, rows, session);
      const hashes = rows.filter(row => row.hasApiHost).map(row => discoveryHash(row._id));
      if (hashes.length) await hosts.deleteMany({ hash2: { $in: hashes } }, { session });
      await tokens.deleteMany({ _id: { $in: rows.map(row => row._id) } }, { session });
      return rows.length === 250 ? rows.at(-1)._id : undefined;
    }, { readConcern: { level: "snapshot" } }));
  } while (after !== undefined);
}

async function rememberIdentities(db, rows, session) {
  const identities = rows.filter(row => row.grainId && row.owner?.user);
  if (!identities.length) return;
  const accounts = await db.collection("users").find({
    _id: { $in: identities.map(row => row.owner.user.accountId) },
  }, { session, projection: { loginCredentials: 1, profile: 1 } }).toArray();
  const byId = new Map(accounts.map(account => [account._id, account]));
  const grains = new Map();
  for (const { grainId, owner: { user } } of identities) {
    const account = byId.get(user.accountId);
    if (!account) continue;
    if (!grains.has(grainId)) grains.set(grainId, new Map());
    grains.get(grainId).set(user.identityId, {
      identityId: user.identityId,
      credentialIds: account.loginCredentials.map(credential => credential.id),
      profile: { displayName: { defaultText: account.profile.name },
        preferredHandle: account.profile.handle, pronouns: account.profile.pronoun },
    });
  }
  for (const [grainId, users] of grains) {
    await db.collection("grains").updateOne({ _id: grainId },
        { $addToSet: { oldUsers: { $each: [...users.values()] } } }, { session });
  }
}

// hash2 cannot be reversed. Compare the two projected sets once at upgrade.
export async function withdrawOrphanDiscovery(client, db) {
  const hosts = db.collection("apiHosts");
  const orphans = await client.withSession({ snapshot: true }, async session => {
    const unmatched = new Map();
    for await (const host of hosts.find({}, { projection: { hash2: 1 }, session })) {
      if (!unmatched.has(host.hash2)) unmatched.set(host.hash2, []);
      unmatched.get(host.hash2).push(host);
    }
    if (unmatched.size) {
      for await (const token of db.collection("apiTokens").find({ hasApiHost: true },
          { projection: { _id: 1 }, session })) {
        if (typeof token._id === "string") unmatched.delete(discoveryHash(token._id));
      }
    }
    return [...unmatched.values()].flat();
  });
  // Issuance always inserts a fresh host. It cannot attach a token to an
  // orphan in place. Match the original pair and avoid a long write transaction.
  for (let i = 0; i < orphans.length; i += 250) {
    const batch = orphans.slice(i, i + 250).map(host => ({
      _id: host._id, hash2: { $eq: host.hash2 ?? null },
    }));
    await hosts.deleteMany({ $or: batch });
  }
}
