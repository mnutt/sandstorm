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

test("packaged schemas describe an interface and decode each advertised payload independently", t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "powerbox-catalog-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  fs.cpSync(fixture, dir, { recursive: true });
  // Only the manifest is exercised. The fixture's sourceMap also expects an app executable.
  fs.writeFileSync(path.join(dir, "test-app"), "");
  execFileSync(spk, ["pack", "-I" + source, "-ktest-app.key", "-ptest-app.capnp:pkgdef", "test.spk"],
      { cwd: dir });
  execFileSync(spk, ["unpack", "test.spk", "unpacked"], { cwd: dir });
  const manifest = capnp.parse(pkg.Manifest, fs.readFileSync(path.join(dir, "unpacked/sandstorm-manifest")));
  const { schemas, tags } = manifest.powerboxCatalog;
  const [iface, struct] = tags;
  assert.equal(iface.name, "TestPowerboxCap");
  assert.ok(iface.methods.includes("read() -> (text: Text)"));
  assert.equal(struct.name, "TestPowerboxCap.PowerboxTag");
  assert.equal(iface.valueType, struct.id);
  assert.equal(struct.valueType, struct.id);

  const value = execFileSync(path.join(root, "bin/capnp"),
      ["eval", "-I" + source, "-b", "test-app.capnp", "testTag"], { cwd: dir });
  const input = capnp.serialize(pkg.InspectPowerboxValues, { schemas, values: [
    { typeId: iface.valueType, value },
    { typeId: struct.id, value: Buffer.from("incomplete") },
    { typeId: struct.id, value },
  ] });
  const output = execFileSync(spk, ["inspect-powerbox-values"], { input });
  assert.deepEqual(capnp.parse(pkg.InspectPowerboxValues.Result, output).values,
      ['(i = 123, s = "foo")', "", '(i = 123, s = "foo")']);
});

test("ApiSession can publish its payload explicitly and older packages can omit the catalog", t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "powerbox-api-catalog-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const options = { cwd: dir, env: { ...process.env, PWD: dir } };
  fs.writeFileSync(path.join(dir, "api.capnp"), `@0x842c95dc5bb73eee;
using Api = import "/sandstorm/api-session.capnp".ApiSession;
const value :Api.PowerboxTag = (canonicalUrl = "https://example.org/calendar");
`);
  function pack(publicTags, filename) {
    fs.writeFileSync(path.join(dir, "pkg.capnp"), `@0xcfa44cbba29bfb66;
using Spk = import "/sandstorm/package.capnp";
const pkgdef :Spk.PackageDefinition = (
  id = "6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh",
  manifest = (appTitle = (defaultText = "Calendar"), appMarketingVersion = (defaultText = "1")),
  alwaysInclude = ["sandstorm-manifest"],
  ${publicTags}
);
`);
    execFileSync(spk, ["pack", "-I" + source, "-k" + path.join(fixture, "test-app.key"),
      "-ppkg.capnp:pkgdef", filename + ".spk"], options);
    execFileSync(spk, ["unpack", filename + ".spk", filename], options);
    return capnp.parse(pkg.Manifest, fs.readFileSync(path.join(dir, filename, "sandstorm-manifest")));
  }

  assert.equal(pack("", "legacy").powerboxCatalog, undefined);
  const { tags, schemas } = pack(`publicTags = [
    (schemaFile = "/sandstorm/api-session.capnp", typeName = "ApiSession",
     valueTypeName = "ApiSession.PowerboxTag")
  ]`, "calendar").powerboxCatalog;
  const [api] = tags;
  assert.equal(api.name, "ApiSession");
  assert.ok(api.methods.some(method => method.startsWith("get(")));
  const value = execFileSync(path.join(root, "bin/capnp"),
      ["eval", "-I" + source, "-b", "api.capnp", "value"], options);
  const input = capnp.serialize(pkg.InspectPowerboxValues, { schemas, values: [{ typeId: api.valueType, value }] });
  const output = execFileSync(spk, ["inspect-powerbox-values"], { input });
  assert.match(capnp.parse(pkg.InspectPowerboxValues.Result, output).values[0],
      /canonicalUrl = "https:\/\/example\.org\/calendar"/);
});
