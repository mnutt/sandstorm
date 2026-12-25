# Publishing Powerbox providers in the app index

A Powerbox request can suggest installing an app even when the user has no matching
grains. Sandstorm searches its local copy of `/apps/index.json`. The marketplace
only needs to publish metadata with that existing download.

## Package authors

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
   verified package. Use the full metadata because the human-readable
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

## Acceptance check

Publish the example, enable app updates, and let Sandstorm refresh the index.
Start a Powerbox request for the example descriptor from a signed-up account.
The picker should show “Install Viewer” without contacting the marketplace.
An unrelated tag should produce no suggestion. Clicking the link opens the
normal shell install flow for the indexed package in another tab.

After installation the installed manifest takes precedence. Open the app,
create a grain, then refresh the original picker. Only a grain advertising
a matching live provision can fulfill the request through the normal user
selection flow. Installing a package alone grants no capability.
