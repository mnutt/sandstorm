import assert from "node:assert/strict";
import test from "node:test";
import { ensureOidcBindingIndex, oidcServiceId } from "../../../shell/imports/oidc/identity.mjs";

function usersWith(...services) {
  return {
    async findOneAsync(query) {
      const rows = services.map(oidc => ({ type: "credential", services: { oidc } }));
      return rows.find(row => Object.entries(query).every(([path, value]) =>
        path.split(".").reduce((document, key) => document?.[key], row) === value));
    },
  };
}

test("OIDC IDs use the same UTF-8 framing as the Rust writer", async () => {
  const id = await oidcServiceId(usersWith(), "https://id.example/é", "user:123");
  assert.equal(id, "oidc-v1:062dd80e4001868b16d8c5acf83b70f9cf7172a58a5b61a8d3ad165ea00f8a77");
});

test("OIDC preserves bound aliases and isolates overlapping subjects across issuers", async () => {
  const issuer = "https://first.example";
  const subject = "shared";
  const users = usersWith({ id: 42, issuer, subject }, { id: subject });
  assert.equal(await oidcServiceId(users, issuer, subject), 42);
  const replacement = await oidcServiceId(users, "https://next.example", subject);
  assert.notEqual(replacement, 42);
  assert.notEqual(replacement, subject);
  await assert.rejects(() => oidcServiceId(usersWith({ id: replacement }), "https://next.example", subject));
  await assert.rejects(() => oidcServiceId(users, issuer, ""));
});

test("Meteor installs the native partial unique index before registering OIDC", async () => {
  let requested;
  await ensureOidcBindingIndex({ createIndex: (...args) => { requested = args; } });
  assert.deepEqual(requested, [
    { "services.oidc.issuer": 1, "services.oidc.subject": 1 },
    { name: "rust_oidc_identity", unique: true, partialFilterExpression: {
      type: "credential", "services.oidc.issuer": { $type: "string" },
      "services.oidc.subject": { $type: "string" },
    } },
  ]);
});
