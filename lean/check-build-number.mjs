import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { registerHooks } from "node:module";
import { promisify } from "node:util";

// Load the real shell modules offline. Stop at the ACME client constructor,
// before any directory lookup, account registration or database operation.
const stubs = {
  "meteor/meteor": "export const Meteor = { settings: { public: {}, replicaNumber: 1 } };",
  "@root/acme": "export default { create(opts) { throw opts; } };",
  "@root/acme/maintainers": "export default { init() {} };",
  "@root/keypairs": "export default { generate() { return {}; } };",
  "@root/csr": "export default null;",
  "@root/pem": "export default null;",
  "/imports/sandstorm-db/db": "export const SandstormDb = null;",
  "/imports/db-deprecated": "export const globalDb = null;",
  "/imports/server/sandcats": "export const getSandcatsAcmeOptions = null;",
};
const hooks = registerHooks({
  resolve(name, context, next) {
    if (Object.hasOwn(stubs, name)) {
      return { url: "data:text/javascript," + encodeURIComponent(stubs[name]), shortCircuit: true };
    }
    if (name.startsWith("/imports/shared/")) {
      name = new URL("../shell" + name + ".js", import.meta.url).href;
    }
    const result = next(name, context);
    return name.endsWith(".js") ? { ...result, format: "module" } : result;
  },
});
const { Meteor } = await import("meteor/meteor");
const { default: getBuildInfo } = await import("../shell/imports/client/build-info.js");
const { createAcmeAccount } = await import("../shell/imports/server/acme.js");
hooks.deregister();

async function check(build, version, agent) {
  Meteor.settings.public.build = build;
  assert.equal(getBuildInfo().build, version);
  await assert.rejects(createAcmeAccount(), { packageAgent: agent });
}

const { stdout } = await promisify(execFile)("lean", ["--run", "BuildNumber.lean"], {
  cwd: import.meta.dirname, encoding: "utf8",
});
const rows = stdout.trim().split("\n");
for (const row of rows) {
  const [build, version] = row.split(" ");
  await check(Number(build), version, "Sandstorm/v" + version);
}
await check("[local]", "[local]", "SandstormDevServer/v0");
console.log(`Matched the shell UI and ACME package agent for ${rows.length} builds and a dev build.`);
