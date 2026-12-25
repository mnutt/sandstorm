import { omit } from "/imports/shared/collection-utils";
import Capnp from "/imports/server/capnp";

const { PowerboxDescriptor } = Capnp.importSystem("sandstorm/powerbox.capnp");

// Bound both startup and the app's getViewInfo RPC. A late reply must not overwrite a
// more recent refresh, and an unresponsive app must not block the user's Meteor connection.
export async function cacheProviderView(db, grainId, started, timeoutMs = 10000) {
  let timer;
  let supervisor;
  let view;
  let finished = false;
  const read = async () => {
    const result = await started;
    if (finished) {
      result.supervisor.close();
      return;
    }

    supervisor = result.supervisor;
    view = supervisor.getMainView().view;
    return view.getViewInfo();
  };

  try {
    const timeout = new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error("Powerbox provider timed out")), timeoutMs);
    });
    const info = await Promise.race([read(), timeout]);
    await db.collections.grains.updateAsync(grainId, {
      $set: { cachedViewInfo: omit(info, "appTitle", "grainIcon") },
    });
  } finally {
    finished = true;
    clearTimeout(timer);
    view?.close();
    supervisor?.close();
  }
}

export async function refreshProvider(db, backend, userId, grainId) {
  if (!userId || !await db.collections.grains.findOneAsync(
      { _id: grainId, userId, trashed: { $ne: true } }, { fields: { _id: 1 } })) {
    return false;
  }

  await cacheProviderView(db, grainId, backend.continueGrain(grainId));
  return true;
}

// Match one provision at a time. In particular, two unrelated capabilities from the same
// app cannot jointly satisfy a query for a single object implementing both interfaces.
export function matchesProvision(query, provision) {
  if (provision.quality === "unacceptable") return false;
  return query.tags.every(wanted => (provision.tags || []).some(offered =>
      wanted.id === offered.id &&
      (!wanted.value || !offered.value || Capnp.matchPowerboxQuery(wanted.value, offered.value))));
}

// Apply exclusions to an individual capability, not to every capability of a grain.
export function provisionQuality(queries, provision) {
  let quality;
  for (const query of queries) {
    if (!query.tags?.length || !matchesProvision(query, provision)) continue;
    if (query.quality === "unacceptable") return;
    if (!quality || query.quality === "preferred") quality = query.quality || "acceptable";
  }

  return quality;
}

function* provisions(entries) {
  if (!Array.isArray(entries)) return;
  for (const entry of entries.slice(0, 32)) {
    if (!entry || typeof entry.descriptor !== "string" || entry.descriptor.length > 4096 ||
        !/^[A-Za-z0-9+/_-]+={0,2}$/.test(entry.descriptor)) continue;

    try {
      const provision = Capnp.parse(
          PowerboxDescriptor, Buffer.from(entry.descriptor, "base64"), { packed: true });
      if (!provision.tags || !provision.tags.length) continue;

      if (provision.quality !== "unacceptable") yield { entry, provision };
    } catch {
      // A malformed advertisement should never prevent the user from picking a grain.
    }
  }
}

// The index is only a prefilter. Always check values and conjunctions on the original descriptor.
export function provisionTagIds(entries) {
  const ids = new Set();
  for (const { provision } of provisions(entries)) {
    for (const tag of provision.tags) ids.add(tag.id);
  }

  return Array.from(ids);
}

function matchingDescription(entries, queries) {
  for (const { entry, provision } of provisions(entries)) {
    if (provisionQuality(queries, provision)) {
      const description = entry.description?.defaultText;
      return typeof description === "string" ? description.slice(0, 256) : "";
    }
  }
}

// Only consult local collections. Never send the query, or fetch assets for matches.
export async function discoverApps(db, userId, descriptors) {
  const queries = descriptors.filter(query => query.tags && query.tags.length);
  if (!userId || !queries.some(query => query.quality !== "unacceptable")) return [];

  const { users, packages } = db.collections;
  if (!await db.isAccountSignedUpAsync(await users.findOneAsync(userId))) return [];

  const actions = await db.collections.userActions.find({ userId },
      { fields: { appId: 1, packageId: 1 } }).fetchAsync();
  const installed = new Set(actions.map(action => action.appId));
  const suggestions = [];
  function suggest(appId, name, entries, packageId, packageUrl = null) {
    if (typeof name !== "string" || !name.trim()) return;
    const description = matchingDescription(entries, queries);
    if (description === undefined) return;
    suggestions.push({ appId, name: name.slice(0, 128), description, packageId, packageUrl });
  }

  const local = await packages.find({
    _id: { $in: actions.map(action => action.packageId) },
    "manifest.metadata.powerboxProvides.0": { $exists: true },
  }, { fields: { appId: 1, "manifest.appTitle": 1, "manifest.metadata.powerboxProvides": 1 } })
      .fetchAsync();
  for (const pkg of local) {
    suggest(pkg.appId, pkg.manifest.appTitle?.defaultText, pkg.manifest.metadata.powerboxProvides,
            pkg._id);
  }

  try {
    const apps = await marketplaceMatches(db, queries);
    for (const app of apps) {
      if (installed.has(app._id)) continue;
      suggest(app._id, app.name, app.powerboxProvides, app.packageId, app.packageUrl);
    }
  } catch (err) {
    console.error("Powerbox marketplace lookup failed:", err);
  }

  return suggestions;
}

async function marketplaceMatches(db, queries) {
  const { settings, appIndex } = db.collections;
  const enabled = await settings.findOneAsync("appUpdatesEnabled");
  if (!enabled?.value) return [];
  const source = await settings.findOneAsync("appIndexUrl");
  if (!source?.value) return [];
  const ids = queries.filter(q => q.quality !== "unacceptable")
      .flatMap(q => q.tags.map(tag => tag.id));
  const apps = await appIndex.find({
    powerboxSource: source.value,
    powerboxTagIds: { $in: ids },
  }, { fields: { name: 1, packageId: 1, powerboxProvides: 1 } }).fetchAsync();
  const prefix = source.value.replace(/\/$/, "") + "/packages/";
  return apps.filter(app => typeof app.packageId === "string" && /^[a-f0-9]{32}$/.test(app.packageId))
      .map(app => ({ ...app, packageUrl: prefix + app.packageId }));
}
