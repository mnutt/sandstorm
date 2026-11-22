import { Meteor } from "meteor/meteor";
import { globalDb as db } from "/imports/db-deprecated";
import { iconSrcForPackage } from "/imports/sandstorm-identicons/helpers";
import { ensureInstalledForUser, newUploadTokenForUser, appInstallPermissions } from "/imports/server/install-server";

const text = (value, limit = 256) => String(value || "").slice(0, limit);
const fail = message => { throw new Meteor.Error(400, message); };
const httpUrl = value => {
  let url;
  try { url = new URL(value); } catch { fail("Invalid package URL."); }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) fail("Invalid package URL.");
  return url.href;
};

// Only account identity supplied by the authenticated bridge is used for writes.
// Package parsing, signature verification and downloads remain with the installer.
export async function rustInstall(accountId, operation, input, beforeWrite) {
  if (!["upload", "download", "retry"].includes(operation)) fail("Unsupported installer operation.");
  const permissions = await appInstallPermissions(db, await Meteor.users.findOneAsync(accountId));
  if (operation === "upload") {
    const token = await newUploadTokenForUser(db, accountId, beforeWrite);
    return {uploadUrl:new URL("/upload/" + token, process.env.ROOT_URL).href};
  }
  const id = input.packageId;
  if (typeof id !== "string" || !/^[a-f0-9]{32}$/.test(id)) fail("Invalid package ID.");
  if (operation === "download" || operation === "retry") {
    const url = input.url ? httpUrl(input.url) : null;
    await ensureInstalledForUser(db, accountId, id, url, operation === "retry", beforeWrite);
  }
  const pkg = await db.collections.packages.findOneAsync(id);
  if (!pkg) return {permissions,packageId:id,status:"missing"};
  const manifest = pkg.manifest;
  const actions = pkg.appId ? await db.collections.userActions.find({userId:accountId,appId:pkg.appId}, {fields:{packageId:1,appVersion:1}}).fetchAsync() : [];
  const olderGrains = manifest ? await db.collections.grains.find({userId:accountId,appId:pkg.appId,appVersion:{$lte:manifest.appVersion},packageId:{$ne:id}}).countAsync() : 0;
  const staticPrefix = "/image-assets";
  return {permissions,packageId:id,status:pkg.status,progress:Number(pkg.progress) || 0,error:text(pkg.error,1024),
    appId:pkg.appId || "",title:text(manifest?.appTitle?.defaultText),description:text(manifest?.metadata?.shortDescription?.defaultText),
    version:text(manifest?.appMarketingVersion?.defaultText), fingerprint:text(pkg.authorPgpKeyFingerprint),
    iconSrc:manifest ? iconSrcForPackage(pkg,"appGrid",staticPrefix) : "",
    installed:actions.some(row => row.packageId === id), newerInstalled:actions.some(row => row.appVersion > manifest?.appVersion), olderGrains};
}
