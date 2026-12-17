import assert from "node:assert/strict";
import test from "node:test";
import { directoryIdentity, lookupDirectory, storedAttributes } from "./directory.mjs";

test("LDAP identity agrees with the native adapter across an endpoint move", () => {
  const config = { ldapUrl: "ldaps://directory.test", ldapBase: "dc=test" };
  const dn = "uid=alice,dc=test";
  const identity = directoryIdentity(config, dn);
  assert.equal(identity.namespace, "130d0eb8c56af48f97ee262d243693c2e1fb77344cbd2fd60d011e5dd2e3d792");
  assert.equal(identity.id, "v1:cabc972c8ef7ad4bd26ca57ed1cfb304acb9f0df621a7a0d8a5965cece144716");
  assert.deepEqual(directoryIdentity({ ldapUrl: "ldaps://new.test", ldapNamespace: identity.namespace }, dn), identity);
  assert.notEqual(directoryIdentity({ ...config, ldapNamespace: "another" }, dn).id, identity.id);
});

test("LDAP retains profile attributes and strips password attributes with options", () => {
  assert.deepEqual(storedAttributes({ dn: "uid=alice", "USERpassword;binary": "sample",
    userPassword: "sample", cn: "Alice" }), { cn: "Alice" });
});

test("LDAP requires LDAPS and both service credentials before connecting", async () => {
  const config = { ldapUrl: "ldaps://directory.test", ldapSearchBindDn: "cn=service", ldapSearchBindPassword: "sample" };
  for (const invalid of [{ ldapUrl: "ldap://directory.test" }, { ldapSearchBindDn: " " }, { ldapSearchBindPassword: "" }]) {
    const result = await lookupDirectory({ username: "alice", ldapPass: "sample" }, { ...config, ...invalid });
    assert.match(result.error.message, /LDAPS and search account credentials/);
  }
});
