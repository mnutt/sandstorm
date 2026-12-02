// Hold the same credential document lock as both account-link writers. The
// final account deletion and its reference checks run in one transaction.
export async function deleteOrphanCredential(users, session, id, eligibility = {}) {
  const selector = { ...eligibility, _id: id, type: "credential", loginCredentials: { $exists: false } };
  const guarded = await users.updateOne(selector, { $inc: { rustShellWriteRevision: 1 } }, { session });
  if (!guarded.matchedCount) return;
  const owner = await users.findOne({ $or: [
    { "loginCredentials.id": id }, { "nonloginCredentials.id": id },
  ] }, { projection: { _id: 1 }, session });
  if (!owner) await users.deleteOne(selector, { session });
}

export async function deleteClaimedAccount(users, session, id) {
  const user = await users.findOneAndDelete({ _id: id, type: "account", "suspended.purging": true },
      { projection: { loginCredentials: 1, nonloginCredentials: 1 }, session });
  if (!user) return false;
  const ids = new Set([...user.loginCredentials, ...(user.nonloginCredentials || [])].map(ref => ref.id));
  for (const credential of ids) await deleteOrphanCredential(users, session, credential);
  return true;
}
