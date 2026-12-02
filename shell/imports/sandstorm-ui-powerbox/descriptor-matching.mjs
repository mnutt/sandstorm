// A provision can veto a match. Only the query can express a preference.
export function descriptorMatches(query, provision, matchValue, covers = false) {
  return (query.tags || []).every(required => (provision.tags || []).some(offered =>
    required.id === offered.id && (!required.value ||
        (!offered.value ? !covers : matchValue(required.value, offered.value, covers)))));
}

export function bestMatch(pairs, matchValue) {
  const rank = ({ query, provision }) => query.quality === "unacceptable" ||
      provision.quality === "unacceptable" ? 0 : query.quality === "preferred" ? 2 : 1;
  if (!pairs.length) return;
  const first = rank(pairs[0]);
  if (pairs.every(pair => rank(pair) === first)) return first ? pairs[0] : undefined;
  const covers = (a, b) => descriptorMatches(a.query, b.query, matchValue, true) &&
      descriptorMatches(a.provision, b.provision, matchValue, true);
  const frontier = [];
  for (const pair of pairs) {
    if (frontier.some(previous => covers(pair, previous) && !covers(previous, pair))) continue;
    for (let i = frontier.length - 1; i >= 0; --i) {
      if (covers(frontier[i], pair) && !covers(pair, frontier[i])) frontier.splice(i, 1);
    }
    frontier.push(pair);
  }
  let best;
  for (const pair of frontier) {
    if (rank(pair) > (best ? rank(best) : 0)) best = pair;
  }
  return best;
}
