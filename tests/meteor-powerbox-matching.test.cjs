// Run under the Meteor dev-bundle Node (the addon uses its ABI).
const { test } = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");
const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || path.resolve(__dirname, "../build/dev");
const capnp = require(path.join(build, "node-capnp/capnp.js"));
const schema = require(path.join(build, "node-capnp/test.capnp"));

test("Powerbox matching uses query and provision specificity, including concrete pointer fields", async () => {
  const { bestMatch, descriptorMatches } = await import("../shell/imports/sandstorm-ui-powerbox/descriptor-matching.mjs");
  const tag = title => ({ id: "view", value: capnp.serialize(schema.TestAllTypes, { textField: title }) });
  const first = tag("first"), second = tag("second");
  const empty = { id: "view", value: capnp.serialize(schema.TestEmptyStruct, {}) };
  function classify(queries, provisions) {
    const matches = queries.flatMap(query => provisions.filter(provision =>
      descriptorMatches(query, provision, capnp.matchPowerboxQuery)).map(provision => ({ query, provision })));
    return bestMatch(matches, capnp.matchPowerboxQuery)?.query;
  }
  const preferred = { tags: [], quality: "preferred" };
  const rejectView = { tags: [empty], quality: "unacceptable" };
  const acceptFirst = { tags: [first], quality: "acceptable" };
  const candidate = { tags: [first, second] };
  for (const queries of [[preferred, rejectView, acceptFirst], [acceptFirst, rejectView, preferred]]) {
    assert.equal(classify(queries, [candidate]), acceptFirst);
    assert.equal(classify(queries, [{ tags: [second] }]), undefined);
    assert.equal(classify(queries, [{ tags: [{ id: "file" }] }]), preferred);
  }
  assert.equal(classify([acceptFirst], [{ tags: [second] }]), undefined);
  assert.equal(classify([acceptFirst], [{ tags: [second, first] }]), acceptFirst);
  assert.equal(classify([acceptFirst], [{ tags: [empty] }, { tags: [first], quality: "unacceptable" }]), undefined);
  assert.equal(classify([acceptFirst], [{ tags: [empty], quality: "preferred" }]), acceptFirst);
  assert.equal(classify([], [candidate]), undefined);
});
