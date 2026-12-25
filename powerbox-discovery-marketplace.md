# Publishing Powerbox providers in the app index

A Powerbox request can suggest installing an app even when the user has no matching
grains. Sandstorm searches its local copy of `/apps/index.json`. The marketplace
only needs to publish metadata with that existing download. Sandstorm builds
its own tag index when it refreshes the download. It checks each candidate’s
complete descriptor locally before showing a suggestion.

## Package authors

### Publish a Cap'n Proto interface

In this example, `document.capnp` defines an interface and a compatible extension.
Use fresh IDs from `capnp id` for new protocols and import the original schema
when implementing an existing protocol.

```capnp
@0xabcdef1234567800;

interface Document @0xabcdef1234567801 {
  # A readable document.
  read @0 () -> (content :Text);
  # Read the document as plain text.
}

interface WritableDocument @0xabcdef1234567811 extends(Document) {
  write @0 (content :Text) -> ();
  # Replace all text in the document.
}
```

In `sandstorm-pkgdef.capnp`, add the following field to the package definition,
alongside `manifest`. Paths are relative to the pkgdef file. Nested names like
`Office.WritableDocument` also work.

```capnp
powerboxExports = [
  (schema = "document.capnp", interfaceName = "WritableDocument",
   description = (defaultText = "Read and edit documents")),
],
```

Both `spk pack` and `spk dev` generate one provision per export. This example
produces **one descriptor containing both interface IDs**. A request for
`Document` alone can match it. The descriptor only includes ancestors of the
exported interface. Returning another interface from a method does not advertise
that interface on the original object.

The running grain must still implement the methods, advertise the corresponding
`UiView.ViewInfo.matchRequests` and grant the appropriate capability. A read-only
grant needs an implementation that restricts editing even when a caller knows the
writable interface ID. Each export describes a capability a new grain can provide.

Check the result without installing the application. These commands verify the
SPK before displaying the interfaces or writing the binary schema bundle.

```sh
spk interfaces editor.spk
spk interfaces --schema editor.spk > editor-schemas.bin
capnp decode -Isrc src/capnp/schema.capnp CodeGeneratorRequest < editor-schemas.bin
```

The final command assumes a Sandstorm source checkout with dependencies installed.
The bundle includes compiled RPC types and documentation comments. Review the
comments, type names and default values before publishing them. The package
doesn't need to ship the original source files. The shell keeps the matching
descriptors when installing the package and omits the schema bundle from its
cached manifest. Use the original SPK to inspect the bundle.

### Supply a descriptor manually

Declare what a newly created grain can supply in `manifest.metadata.powerboxProvides`
in `sandstorm-pkgdef.capnp`. Each entry describes one capability. Include a short,
plain-text explanation of the operation and any setup the user will need.

```capnp
powerboxProvides = [
  (descriptor = "EAZQAQEAABEBF1EEAQH/782rEDJUdpgAAAA=",
   description = (defaultText = "View Word documents")),
],
```

This example uses a **fictional** Word viewer interface ID. Generate the descriptor
with the real tags from your grain's `UiView.ViewInfo.matchRequests`. For example,
run this from a Sandstorm checkout to reproduce the example above.

```sh
echo '(tags = [(id = 0x9876543210abcdef)])' |
  capnp encode --packed -Isrc src/sandstorm/powerbox.capnp PowerboxDescriptor |
  base64 | tr -d '\n'
```

A request for a viewer requires a provider of a viewer interface. Accepting an
offered document is a separate Powerbox operation. Advertising a generic file tag
alone could suggest the app for unrelated requests. Include any format constraints
in the descriptor's tag values. The description is for humans and plays no role
in protocol matching.

## Marketplace implementation

1. Update the package schema used by the SPK verifier and importer. Read
   `VerifiedInfo.metadata.powerboxProvides` (field 20 of `Metadata`) from the
   verified package. Also read `Metadata.powerboxSchemas` (field 21) and the
   optional `PowerboxProvision.interfaceId` (field 2). Use the full metadata
   because the human-readable
   `spk verify` output can abbreviate long text.
2. Store entries per package version. Publish the selected release's list as
   **top-level `powerboxProvides` on each app record** in `/apps/index.json`.
   Keep the usual app fields. An absent field or an empty list means no suggestions.
   Replace previous advertisements on upgrade and remove them on delisting.
3. Display the localized descriptions on the app detail page under “Provides”.
   Escape all publisher text. Review the claims alongside the rest of the listing.

Example app record excerpt with an illustrative app ID and package ID

```json
{
  "appId": "example-viewer",
  "packageId": "b5bb9d8014a0f9b1d61e21e796d78dcc",
  "name": "Viewer",
  "powerboxProvides": [
    {
      "descriptor": "EAZQAQEAABEBF1EEAQH/782rEDJUdpgAAAA=",
      "description": { "defaultText": "View Word documents" }
    }
  ]
}
```

- Publish at most 32 entries per app. Each descriptor is one packed, framed
  Cap'n Proto `PowerboxDescriptor` encoded as base64, at most 4096 characters.
  The shell accepts standard and URL-safe alphabets. Preserve the bytes so
  64-bit tag IDs and opaque `AnyPointer` values survive JSON conversion.
- Validate with bounded decoding. Skip malformed, empty and `unacceptable`
  provisions. Use positive advertisements only. Keep descriptions within
  256 characters. The shell currently displays `description.defaultText`.
- Do not put secrets, document names, user-specific data or capability tokens
  in these public fields. No per-request search endpoint, remote icon lookup
  or tracking URL is needed.

## Per-package schemas and documentation

Keep `powerboxSchemas` out of the bulk JSON index. Servers can match the existing
descriptors locally. For a schema-aware app detail page, use this procedure.

1. Read the optional `Data` as one framed, unpacked `capnp/schema.capnp`
   `CodeGeneratorRequest`. Only `nodes` and `sourceInfo` are populated. This is
   an RPC type graph, with no guarantee of a complete source tree or annotation
   declarations. Keep the existing 8 MiB manifest bound, apply traversal and
   nesting limits, and treat package data as untrusted even after verification.
2. Index nodes and source information by their 64-bit IDs **within a package**.
   For each nonzero `interfaceId`, find the root interface node. Walk
   `interface.superclasses` with a visited set. Resolve each method's
   `paramStructType` and `resultStructType` in the same bundle. Documentation
   for a method is at its position in `sourceInfo.members` for the defining
   interface. Escape text before rendering.
3. Display declared and inherited methods, the implementing package and its
   release. A zero or absent root ID means a manual descriptor. Display its
   localized description even when schema documentation is unavailable.
   Serialize any exposed 64-bit IDs as decimal strings to avoid JSON precision loss.
4. Keep definitions from different packages separate even when they share an
   interface ID. A signature identifies a package publisher. It confers no
   ownership of the protocol. No central registration, compatibility filtering
   or schema hash is required. Skip invalid schema documentation without
   breaking discovery for other applications.

## Acceptance check

Publish the example, enable app updates, and let Sandstorm refresh the index.
Start a Powerbox request for the example descriptor from a signed-up account.
With no local matches the picker should offer to install Viewer without
contacting the marketplace. When local matches exist, the picker should show
available providers first, followed by creation actions under “Installed apps”.
Marketplace matches follow installed apps in the same list. Search for a
marketplace-only match and check that the installed apps heading disappears.
An unrelated tag should produce no suggestion.

Select Install and check the normal shell confirmation inside the picker.
Going back should preserve the request. After confirmation, the installed
manifest takes precedence. Select a creation action. Sandstorm reads the new
grain's live view information and refreshes the original request. A matching
provider opens in the picker. A grain that needs setup can be opened separately
before refreshing. Refresh reads the current view information from that grain
before rerunning the query. If startup or the view lookup takes more than ten
seconds, the picker offers the setup prompt. Installing an app and creating a
grain grant no capability.
