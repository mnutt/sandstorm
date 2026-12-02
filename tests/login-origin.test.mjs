import assert from "node:assert/strict";
import { test } from "node:test";
import { canonicalLoginOrigin } from "../shell/imports/server/login-origin.mjs";

test("mail and OAuth use canonical registered origins", async () => {
  const root = "https://primary.example";
  const domains = { findOneAsync: async ({ _id }) => _id === "custom.example" && { _id } };
  for (const host of ["primary.example", "custom.example"]) {
    const origin = "https://" + host;
    assert.equal(await canonicalLoginOrigin(origin + ":443/", root, domains, true), origin);
    assert.equal(await canonicalLoginOrigin(origin + "/account", root, domains), origin);
    assert.equal(await canonicalLoginOrigin(origin + "/account", root, domains, true), null);
    for (const url of ["http://" + host, origin + ":444", "https://user@" + host]) {
      assert.equal(await canonicalLoginOrigin(url, root, domains), null);
    }
  }
  assert.equal(await canonicalLoginOrigin("https://unknown.example", root, domains), null);
  assert.equal(await canonicalLoginOrigin("http://custom.example:6080", "http://primary.example:6080", domains),
      "http://custom.example:6080");
});
