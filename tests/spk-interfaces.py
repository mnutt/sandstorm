"""End-to-end checks for spk pack and spk interfaces. Run from the repository root."""

import base64
import re
import subprocess
import tempfile
import unittest
from pathlib import Path


def spk(*args, error=False):
    result = subprocess.run(["bin/spk", *args], capture_output=True)
    if error:
        if result.returncode == 0:
            raise AssertionError("unexpected success: " + str(args))
        return result.stderr.decode()
    if result.returncode:
        raise AssertionError(result.stderr.decode())
    return result.stdout


def decode(schema, root, data, *options):
    return subprocess.check_output(
        ["bin/capnp", "decode", "-Isrc", *options, "src/" + schema, root],
        input=data).decode()


class PowerboxExportTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        self.package = self.path / "editor.spk"
        self.key = self.path / "keyring"
        self.key.touch()
        self.app_id = spk("keygen", "-q", "-k", self.key).decode().strip()
        (self.path / "document.capnp").write_text("""
            @0xaaa0000000000001;
            interface Document @0xaaa0000000000002 {
              # A readable document.
              read @0 () -> (lines :List(Line));
              # Read the lines.
            }
            struct Line { text @0 :Text; next @1 :Line; }
            const privateConstant :Text = "not for publication";
        """)
        (self.path / "editor.capnp").write_text("""
            @0xaaa0000000000003;
            using Document = import "document.capnp".Document;
            interface Writable @0xaaa0000000000004 extends(Document) {
              write @0 (content :Text) -> ();
            }
            interface Versioned @0xaaa0000000000005 extends(Document) {}
            struct Office {
              interface Editor @0xaaa0000000000006 extends(Writable, Versioned) {
                save @0 (revision :UInt32) -> ();
              }
            }
            interface Unrelated { secret @0 () -> (); }
        """)

    def pack(self, *names, error=False):
        exports = ", ".join(
            f'(schema = "editor.capnp", interfaceName = "{name}", '
            f'description = (defaultText = "{name} provider"))' for name in names)
        definition = self.path / "example.capnp"
        definition.write_text(f"""
            @0xaaa0000000000007;
            using Spk = import "/sandstorm/package.capnp";
            const pkgdef :Spk.PackageDefinition = (
              id = "{self.app_id}",
              manifest = (appTitle = (defaultText = "Editor"),
                appMarketingVersion = (defaultText = "1.0"),
                metadata = (powerboxProvides = [(descriptor = "EAZQAQEAABEBF1EEAQH/782rEDJUdpgAAAA=")])),
              alwaysInclude = ["sandstorm-manifest"],
              powerboxExports = [{exports}],
            );
        """)
        return spk("pack", "-Isrc", "-k", self.key, "-p", str(definition) + ":pkgdef",
                   self.package, error=error)

    def test_signed_package(self):
        self.pack("Office.Editor", "Writable")
        # Inspection must work without the build inputs.
        for file in self.path.glob("*.capnp"):
            file.unlink()
        listing = spk("interfaces", self.package).decode()
        self.assertIn("Editor @0xaaa0000000000006", listing)
        self.assertIn("Editor.save(revision :UInt32)", listing)
        self.assertIn("Writable.write(content :Text)", listing)
        self.assertEqual(listing.count("Document.read() -> (lines :List(Line))"), 2)

        bundle = spk("interfaces", "--schema", self.package)
        nodes = decode("capnp/schema.capnp", "CodeGeneratorRequest", bundle)
        self.assertEqual(nodes.count('displayName = "document.capnp:Line"'), 1)
        self.assertIn("A readable document.", nodes)
        self.assertIn("Read the lines.", nodes)
        self.assertNotIn("Unrelated", nodes)
        self.assertNotIn("not for publication", nodes)
        self.assertNotIn(str(self.path), nodes)

        out = self.path / "unpacked"
        spk("unpack", self.package, out)
        manifest = decode("sandstorm/package.capnp", "Manifest",
                          (out / "sandstorm-manifest").read_bytes())
        self.assertIn('defaultText = "Office.Editor provider"', manifest)
        self.assertIn("interfaceId = " + str(0xaaa0000000000006), manifest)
        manual, editor, writable = re.findall(r'descriptor = "([^"]+)"', manifest)
        self.assertEqual(manual, "EAZQAQEAABEBF1EEAQH/782rEDJUdpgAAAA=")
        for descriptor, expected in [(editor, [2, 4, 5, 6]), (writable, [2, 4])]:
            decoded = decode("sandstorm/powerbox.capnp", "PowerboxDescriptor",
                             base64.b64decode(descriptor), "--packed")
            self.assertEqual([int(x) for x in re.findall(r'id = (\d+)', decoded)],
                             [0xaaa0000000000000 + x for x in expected])

    def test_generic_base(self):
        (self.path / "editor.capnp").write_text("""
            @0xaaa0000000000003;
            struct Item { title @0 :Text; }
            interface Store(T) {
              get @0 () -> (item :T);
              lookup @1 [Key] (key :Key) -> (item :T);
            }
            interface Library extends(Store(Item)) {}
        """)
        self.pack("Library")
        listing = spk("interfaces", self.package).decode()
        self.assertIn("Store(Item).get() -> (item :Item)", listing)
        self.assertIn("Store(Item).lookup[Key](key :Key) -> (item :Item)", listing)
        self.pack("Store")
        listing = spk("interfaces", self.package).decode()
        self.assertIn("Store(T).get() -> (item :T)", listing)

    def test_type_listing(self):
        (self.path / "editor.capnp").write_text("""
            @0xaaa0000000000003;
            struct Outer(T) { struct Inner { item @0 :T; } }
            struct Item { title @0 :Text; }
            interface Library {
              get @0 [T] (item :T) -> (copy :T);
              send @1 (s :AnyStruct, c :Capability, l :AnyList, p :AnyPointer) -> ();
              read @2 () -> (result :Outer(Item).Inner);
            }
        """)
        self.pack("Library")
        listing = spk("interfaces", self.package).decode()
        self.assertIn("Library.get[T](item :T) -> (copy :T)", listing)
        self.assertIn("s :AnyStruct, c :Capability, l :AnyList, p :AnyPointer", listing)
        self.assertIn("result :Outer(Item).Inner", listing)

    def test_invalid_package(self):
        self.pack("Writable")
        self.package.write_bytes(b"invalid" + self.package.read_bytes())
        for options in [[], ["--schema"]]:
            result = subprocess.run(["bin/spk", "interfaces", *options, self.package],
                                    capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, b"")

    def test_manual_only(self):
        self.pack()
        self.assertIn(b"No bundled Powerbox interfaces", spk("interfaces", self.package))
        self.assertIn("no bundled Powerbox schemas",
                      spk("interfaces", "--schema", self.package, error=True))

    def test_invalid_exports(self):
        self.assertIn("Expected a Cap'n Proto interface", self.pack("Office", error=True))
        self.assertIn("no such nested declaration", self.pack("Missing", error=True))
        self.assertIn("At most 32", self.pack(*(["Writable"] * 32), error=True))


if __name__ == "__main__":
    unittest.main()
