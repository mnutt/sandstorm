import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
import test from "node:test";
import { nativeLogoutEndpoint, signingCertificate } from "../../../shell/imports/server/accounts/saml/signing-certificate.mjs";

test("dual-shell metadata publishes the certificate of the active RSA pair", () => {
  const pairs = ["oidc-test-key.pem", "oidc-other-test-key.pem"].map(name => {
    const path = fileURLToPath(new URL("../../server/tests/fixtures/" + name, import.meta.url));
    const certificate = execFileSync("openssl", [
      "req", "-new", "-x509", "-days", "1", "-subj", "/CN=SAML test", "-key", path,
    ], { encoding: "utf8" });
    return { privateKey: readFileSync(path, "utf8"), certificate };
  });
  assert.equal(signingCertificate(undefined), undefined);
  assert.equal(signingCertificate({ ...pairs[0], privateKey: { key: pairs[0].privateKey } }), undefined);
  assert.equal(signingCertificate(pairs[0]), pairs[0].certificate);
  assert.equal(signingCertificate({ ...pairs[0], certificate: pairs[1].certificate }), undefined);
  assert.equal(signingCertificate(pairs[1]), pairs[1].certificate);
});

test("native logout metadata requires a usable IdP Redirect endpoint", () => {
  assert.equal(nativeLogoutEndpoint("https://idp.test/logout?tenant=one"), true);
  for (const url of ["http://idp.test/logout", "https://user@idp.test/logout",
    "https://idp.test/logout#", "https://idp.test/logout?RelayState="]) {
    assert.equal(nativeLogoutEndpoint(url), false);
  }
});
