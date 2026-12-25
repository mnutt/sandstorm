import { omit } from "/imports/shared/collection-utils";
import Capnp from "/imports/server/capnp";

const { PowerboxDescriptor } = Capnp.importSystem("sandstorm/powerbox.capnp");

// Populate the same cache as a normal session before re-running the picker query.
export async function cacheProviderView(db, grainId, supervisor) {
  const { view } = supervisor.getMainView();
  try {
    const info = await view.getViewInfo();
    await db.collections.grains.updateAsync(grainId, {
      $set: { cachedViewInfo: omit(info, "appTitle", "grainIcon") },
    });
  } finally {
    view.close();
  }
}

// Match one provision at a time. In particular, two unrelated capabilities from the same
// app cannot jointly satisfy a query for a single object implementing both interfaces.
export function matchesProvision(query, provision) {
  if (provision.quality === "unacceptable") return false;
  return query.tags.every(wanted => (provision.tags || []).some(offered =>
      wanted.id === offered.id &&
      (!wanted.value || !offered.value || Capnp.matchPowerboxQuery(wanted.value, offered.value))));
}

function matchingDescription(entries, queries) {
  if (!Array.isArray(entries)) return;
  for (const entry of entries.slice(0, 32)) {
    if (!entry || typeof entry.descriptor !== "string" || entry.descriptor.length > 4096 ||
        !/^[A-Za-z0-9+/_-]+={0,2}$/.test(entry.descriptor)) continue;

    try {
      const provision = Capnp.parse(
          PowerboxDescriptor, Buffer.from(entry.descriptor, "base64"), { packed: true });
      if (!provision.tags || !provision.tags.length) continue;

      let matched = false;
      let excluded = false;
      for (const query of queries) {
        if (matchesProvision(query, provision)) {
          if (query.quality === "unacceptable") excluded = true;
          else matched = true;
        }
      }

      if (matched && !excluded) {
        const description = entry.description && entry.description.defaultText;
        return typeof description === "string" ? description.slice(0, 256) : "";
      }
    } catch {
      // A malformed advertisement should never prevent the user from picking a grain.
    }
  }
}

// Only consult local collections. Never send the query, or fetch assets for matches.
export async function discoverApps(db, userId, descriptors) {
  const queries = descriptors.filter(query => query.tags && query.tags.length);
  if (!userId || !queries.some(query => query.quality !== "unacceptable")) return [];

  const { users, settings, packages, appIndex } = db.collections;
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

  const enabled = await settings.findOneAsync("appUpdatesEnabled");
  if (!enabled || !enabled.value) return suggestions;
  const source = await settings.findOneAsync("appIndexUrl");
  if (!source || !source.value) return suggestions;
  const apps = await appIndex.find({
    powerboxSource: source.value,
    "powerboxProvides.0": { $exists: true },
  }, { fields: { name: 1, packageId: 1, powerboxProvides: 1 } }).fetchAsync();
  for (const app of apps) {
    if (installed.has(app._id) || typeof app.packageId !== "string" ||
        !/^[a-f0-9]{32}$/.test(app.packageId)) continue;
    const url = source.value.replace(/\/$/, "") + "/packages/" + app.packageId;
    suggest(app._id, app.name, app.powerboxProvides, app.packageId, url);
  }

  return suggestions;
}
