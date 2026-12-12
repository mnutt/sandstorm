import Capnp from "/imports/server/capnp";

export function matchesHostedDescriptor(query, offers) {
  return query.tags && query.tags.length > 0 && offers.some(offer =>
    (offer.tags || []).length > 0 && query.tags.every(tag => offer.tags.some(candidate =>
      candidate.id === tag.id && (!candidate.value || !tag.value ||
        Capnp.matchPowerboxQuery(tag.value, candidate.value)))));
}

export async function canUseSystemPowerbox(db, accountId) {
  const account = await db.getUser(accountId);
  return !!account && !account.suspended && await db.isAccountSignedUpAsync(account);
}
