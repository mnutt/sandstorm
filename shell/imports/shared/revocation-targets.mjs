// Resolve every selected share before offering to revoke any of them.
export function revocationTargets(shares, byId) {
  const directTokens = [];
  const roots = new Map();
  for (const share of shares) {
    if (!share.parentToken) {
      directTokens.push(share);
      continue;
    }
    let token = share;
    const seen = new Set();
    while (token.parentToken) {
      if (seen.has(token._id) || !Object.hasOwn(byId, token.parentToken)) return null;
      seen.add(token._id);
      token = byId[token.parentToken];
    }
    roots.set(token._id, token);
  }
  return { directTokens, rootTokens: [...roots.values()] };
}
