import { MongoInternals } from "meteor/mongo";

export function withCredentialTransaction(body) {
  const { client, db } = MongoInternals.defaultRemoteCollectionDriver().mongo;
  return client.withSession(session => session.withTransaction(() => body(session, db), {
    readConcern: { level: "snapshot" },
  }));
}
