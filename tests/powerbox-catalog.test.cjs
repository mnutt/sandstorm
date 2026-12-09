// Run with the same Node version used to build node_modules/capnp.node.
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const capnp = require("../node_modules/capnp.js");

const root = path.join(__dirname, "..");
const source = path.join(root, "src");
const fixture = path.join(source, "sandstorm/test-app");
const spk = path.join(root, "bin/spk");
const pkg = capnp.importSystem("sandstorm/package.capnp");

test("packaged catalog describes interface methods and tag field types", t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "powerbox-catalog-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  fs.cpSync(fixture, dir, { recursive: true });
  // Only the manifest is exercised. The fixture's sourceMap also expects an app executable.
  fs.writeFileSync(path.join(dir, "test-app"), "");
  execFileSync(spk, ["pack", "-I" + source, "-ktest-app.key", "-ptest-app.capnp:pkgdef", "test.spk"],
      { cwd: dir });
  execFileSync(spk, ["unpack", "test.spk", "unpacked"], { cwd: dir });
  const manifest = capnp.parse(pkg.Manifest, fs.readFileSync(path.join(dir, "unpacked/sandstorm-manifest")));
  const { tags } = manifest.powerboxCatalog;
  const [iface, struct] = tags;
  assert.equal(iface.name, "TestPowerboxCap");
  assert.ok(iface.methods.includes("read() -> (text: Text)"));
  assert.equal(struct.name, "TestPowerboxCap.PowerboxTag");
  assert.deepEqual(iface.fields, ["i: UInt32", "s: Text"]);
  assert.deepEqual(struct.fields, iface.fields);
});

test("ApiSession can publish its payload explicitly and older packages can omit the catalog", t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "powerbox-api-catalog-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const options = { cwd: dir, env: { ...process.env, PWD: dir } };
  function pack(powerboxTags, filename) {
    fs.writeFileSync(path.join(dir, "pkg.capnp"), `@0xcfa44cbba29bfb66;
using Spk = import "/sandstorm/package.capnp";
const pkgdef :Spk.PackageDefinition = (
  id = "6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh",
  manifest = (appTitle = (defaultText = "Calendar"), appMarketingVersion = (defaultText = "1")),
  alwaysInclude = ["sandstorm-manifest"],
  ${powerboxTags}
);
`);
    execFileSync(spk, ["pack", "-I" + source, "-k" + path.join(fixture, "test-app.key"),
      "-ppkg.capnp:pkgdef", filename + ".spk"], options);
    execFileSync(spk, ["unpack", filename + ".spk", filename], options);
    return capnp.parse(pkg.Manifest, fs.readFileSync(path.join(dir, filename, "sandstorm-manifest")));
  }

  fs.writeFileSync(path.join(dir, "outer.capnp"), `@0xc9202381975f6aed;
struct Outer(A) { struct Inner { value @0 :A; } }
`);
  fs.writeFileSync(path.join(dir, "provider.capnp"), `@0xdac3983843e6b209;
interface Provider {
  generate @0 (request :Request, sink :Sink) -> (result :Sink.Request);
  dispatch @1 Request -> Message;
  send @2 Request -> stream;
  boxes @3 (pair :Pair(List(Message), Request), nested :Pair(Text, Message).Inner) -> (sink :Sink);
  echo @4 [Item] (item :Item) -> (item :Item);
  outer @5 () -> (value :import "outer.capnp".Outer(Message).Inner);
}
interface Sink { struct Request { value @0 :Text; } }
struct Request { messages @0 :List(List(Message)); }
struct Message { union { retry @0 :Request; role @1 :Role; } }
enum Role { user @0; assistant @1; }
struct Pair(A, B) {
  first @0 :A;
  second @1 :B;
  struct Inner { value @0 :B; }
}
struct Unused { secret @0 :Text; }
`);
  const provider = pack('powerboxTags = [(schemaFile = "provider.capnp", typeName = "Provider")]', "provider");
  const catalog = provider.powerboxCatalog;
  const byId = new Map(catalog.types.map(type => [type.id, type]));
  const [request, sink, result] = byId.get(catalog.tags[0].id).members[0].fieldTypes.map(id => byId.get(id));
  assert.equal(request.name, "Request");
  assert.equal(sink.kind, "interfaceType");
  assert.equal(result.name, "Request");
  assert.notEqual(result.id, request.id);
  assert.equal(request.members[0].text, "messages: List(List(Message))");
  const message = byId.get(request.members[0].fieldTypes[0]);
  const [, dispatch, send] = byId.get(catalog.tags[0].id).members;
  assert.equal(dispatch.text, "dispatch Request -> Message");
  assert.deepEqual(dispatch.fieldTypes, [request.id, message.id]);
  assert.equal(send.text, "send Request -> stream");
  assert.deepEqual(send.fieldTypes, [request.id]);
  assert.deepEqual(message.members.map(member => member.unionCase), [true, true]);
  assert.deepEqual(message.members[0].fieldTypes, [request.id]);
  const role = byId.get(message.members[1].fieldTypes[0]);
  assert.equal(role.kind, "enumType");
  assert.deepEqual(role.members.map(member => member.text), ["user", "assistant"]);
  const [boxes, echo, outer] = byId.get(catalog.tags[0].id).members.slice(3);
  assert.equal(boxes.text, "boxes(pair: Pair(List(Message), Request), nested: Pair(Text, Message).Inner) -> (sink: Sink)");
  const linked = boxes.fieldTypes.map((id, i) => {
    const name = boxes.text.slice(boxes.typeOffsets[i]).match(/^\w+/)[0];
    return [name, byId.get(id).name];
  });
  assert.deepEqual(linked, [["Pair", "Pair(A, B)"], ["Message", "Message"], ["Request", "Request"],
    ["Pair", "Pair(A, B)"], ["Message", "Message"], ["Inner", "Inner"], ["Sink", "Sink"]]);
  assert.deepEqual(byId.get(boxes.fieldTypes[0]).members.map(m => m.text), ["first: A", "second: B"]);
  assert.equal(byId.get(boxes.fieldTypes[5]).members[0].text, "value: B");
  assert.equal(echo.text, "echo [Item](item: Item) -> (item: Item)");
  assert.equal(outer.text, "outer() -> (value: Outer(Message).Inner)");
  assert.equal(byId.size, catalog.types.length);
  assert.ok(!catalog.types.some(type => type.name === "Unused"));

  assert.equal(pack("", "legacy").powerboxCatalog, undefined);
  const { tags } = pack(`powerboxTags = [
    (schemaFile = "/sandstorm/api-session.capnp", typeName = "ApiSession",
     valueTypeName = "ApiSession.PowerboxTag")
  ]`, "calendar").powerboxCatalog;
  const [api] = tags;
  assert.equal(api.name, "ApiSession");
  assert.ok(api.methods.includes("get(path: Text, context: Context, ignoreBody: Bool) -> Response"));
  assert.ok(api.fields.includes("canonicalUrl: Text"));
});
