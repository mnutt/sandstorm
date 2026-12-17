import { Meteor } from "meteor/meteor";
import { withCredentialTransaction } from "./accounts/credentials/credential-transactions";

// The account write conflicts with retirement's deletion of the same document.
// Start the supervisor only after this transaction commits.
export function publishOwnedGrain(grain) {
  return withCredentialTransaction(async (session, db) => {
    const owner = await db.collection("users").updateOne({
      _id: grain.userId, type: "account", suspended: { $exists: false },
      $or: [{ expires: { $exists: false } }, { expires: { $gt: new Date() } }],
    }, { $inc: { rustShellWriteRevision: 1 } }, { session });
    if (!owner.matchedCount) throw new Meteor.Error("grain-owner-unavailable", "Grain owner unavailable.");
    await db.collection("grains").insertOne(grain, { session });
  });
}
