import assert from "node:assert/strict";
import Capnp from "/imports/server/capnp";
import { hostedQuality } from "/imports/sandstorm-ui-powerbox/matching";

describe("Powerbox descriptor quality", function () {
  const { PowerboxDescriptor } = Capnp.importSystem("sandstorm/powerbox.capnp");
  const pack = descriptor => Capnp.parse(PowerboxDescriptor,
      Capnp.serializePacked(PowerboxDescriptor, descriptor), { packed: true });
  const type = id => Capnp.serialize(PowerboxDescriptor, { tags: [{ id }] });
  const match = (queries, provisions) =>
      hostedQuality(queries.map(pack), provisions.map(pack), Capnp.matchPowerboxQuery);

  it("prefers a specific exclusion in either query order", function () {
    const general = { tags: [{ id: "1" }], quality: "preferred" };
    const specific = { tags: [{ id: "1", value: type("2") }] };
    const exclude = { ...specific, quality: "unacceptable" };
    assert.equal(match([general, exclude], [specific]), undefined);
    assert.equal(match([exclude, general], [specific]), undefined);
    assert.equal(match([exclude, general], [{ tags: [{ id: "1", value: type("3") }] }]),
        "preferred");
  });

  it("resolves competing provisions by the queries they can satisfy", function () {
    const file = { tags: [{ id: "1" }] };
    const video = { tags: [{ id: "1" }, { id: "2" }] };
    const excluded = { ...video, quality: "unacceptable" };
    for (const offers of [[file, excluded], [excluded, file]]) {
      assert.equal(match([file], offers), "acceptable");
      assert.equal(match([video], offers), undefined);
    }
    assert.equal(match([file], [{ ...file, quality: "preferred" }]), "acceptable");
  });

  it("matches any occurrence of a repeated tag ID and handles empty queries", function () {
    const one = { id: "1", value: type("2") };
    const two = { id: "1", value: type("3") };
    assert.equal(match([{ tags: [one] }], [{ tags: [one, two] }]), "acceptable");
    assert.equal(match([{ tags: [] }], [{ tags: [one] }]), "acceptable");
  });
});
