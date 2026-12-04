// Standalone registrations contain hostnames. Scheme and port come from the deployment.
export async function canonicalLoginOrigin(value, rootUrl, standaloneDomains, originOnly = false) {
  let destination;
  try {
    destination = new URL(value);
  } catch {
    return null;
  }

  const trusted = new URL(rootUrl);
  if (!["https:", "http:"].includes(trusted.protocol) || destination.username || destination.password ||
      destination.protocol !== trusted.protocol || destination.port !== trusted.port ||
      (originOnly && (destination.pathname !== "/" || destination.search || destination.hash))) {
    return null;
  }

  if (destination.hostname !== trusted.hostname) {
    const registered = await standaloneDomains.findOneAsync({ _id: destination.hostname }, { fields: { _id: 1 } });
    if (!registered) return null;
    trusted.hostname = registered._id;
  }
  return trusted.origin === destination.origin ? trusted.origin : null;
}
