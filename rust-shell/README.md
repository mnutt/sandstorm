# Experimental Rust shell

A separate Rust/Axum process serving a static Svelte 5 / TypeScript frontend.
This is an initial spike for `~/docs/sandstorm/new-architecture.md`, using
native Mongo-backed session validation, profile operations, notifications, and grain/app lists when installed.
Standalone runs use fixtures, including a separate C++ capability fixture for
browser → Rust → C++ RPC. Installed sign-in runs in Rust. Grain sessions and other unported commands use a private Meteor bridge.

Run the full Rust shell suite from the repository root with `make test-rust-shell`. See [Validation](#validation) for the shorter development loop and individual suites.

## Storage boundary

`server/src/read_model.rs` defines typed application read models; RPC builders and
Mongo documents stay on opposite sides of this boundary. `session.rs` coordinates
authenticated reads/writes and the remaining Meteor commands. `repository/` owns BSON
queries, existing login-token validation, list projections, and one shared database
change stream. Database failures fail closed without deleting the login cookie or
falling back to Meteor. The shell opens `/rpc` directly. After checking the host,
origin and session cookie, Rust sends a JSON text frame with the account,
fixture flag, main shell availability and build ID. Signed-out browsers receive
a null account and public settings, then listen for settings changes on the
same socket. Sending an application message closes that socket. Only authenticated
sessions and explicit fixture runs continue with binary Cap'n Proto RPC. Their
first shell snapshot includes presentation settings and later snapshots send
replacements when settings change. The shared viewer uses its own protocol.

Mongo change events refresh one server-wide copy of public settings. The shell
adds policy and expiry information from the authorized account to its own
snapshot. These fields never enter the public cache.
Native operations work in that configuration. Opening a grain still needs the
bridge. The bridge read adapter is retained for isolated fixtures.

`repository/writes.rs` owns authorization and transaction completion. Domain methods
return an outcome to this owner, which commits successful writes and aborts rejected
ones. Cancellation uses the driver's asynchronous abort-on-drop. Driver errors retain
their source and transaction labels; an unknown commit acknowledgement may retry the
same commit once, but never the transaction body. `application_error.rs` maps adapter
errors to safe public responses, including an explicit uncertain-outcome message.

Rust-owned backup and pending-deletion records use typed BSON models in
`repository/records.rs`. Backup expiry/state indexes are ordinary indexes, not TTL:
the durable cleanup obligation must survive until file deletion is acknowledged.
The shared change stream routes shell, TLS, and file-cleanup invalidations by their
collection dependencies. Stream epochs detect observation gaps even when health
notifications coalesce. Notification sender and grain-title lookups are batched
per page, with account-scoped sharing queries.

`domain.rs` holds the values shared by storage and the C++ adapter. `backend.rs`
owns private Cap'n Proto connections and drives each connection for the lifetime
of its request; it has no database or HTTP dependency. `cleanup.rs` coordinates
durable deletion with backend acknowledgements. Independent cleanup jobs run
concurrently, deduplicated by resource, without a global task quota. `file_jobs.rs`
coordinates upload/restore and cleanup of the same archive.

The bundle provides `RUST_SHELL_MONGO_URL` using the same private Mongo configuration
as Meteor. No schema migration or second session store is needed. Native logout
deletes the hashed linked-session record. Rust initiates provider logout for sessions
established with SAML. Upstream token removal, suspension, and expiry revoke native
access too. Idle subscriptions revalidate authorization independently of UI changes.

Grain lists use one combined owned/shared query, filtering and sorting before
paging. The root menu uses that same query. App-list versions hash account-visible
data, not global database activity. Change-stream interruption closes live
subscriptions; reconnect reads fresh authorized snapshots.

With Meteor unavailable an already authenticated browser can reload and read live
grain/app lists, edit profiles, and upload/display avatars. Sign-in and credential settings also run natively. Opening grains still uses Meteor. App/grain icons load directly through Rust, including persisted SVG/PNG assets.
When the Rust shell is enabled, gateway HTTPS startup reads persisted `tlsKeys`
through Rust's private local RPC source, independently of Meteor. The source uses
the shared Mongo change stream for certificate replacement/removal. Database or
Rust outages retain the gateway's last working keys; explicit removal clears them.
Installations without the Rust shell continue using Meteor's key subscription.

`make -C rust-shell test-mongo` starts a disposable single-node Mongo replica set
using the bundled `mongod7`. It exercises reads, live updates, account isolation,
and session revocation without any Meteor process or bridge. It never accepts an
installed database URI. It also checks idle expiry and Mongo restart recovery.
The normal test suite covers the fixture bridge and RPC. `test-recovery` starts
a standalone Rust installation and verifies authenticated reload,
live grain/app writes, native profile edits and avatars, live suspension, and
durable native logout.

For the optional build-308 upgrade gate, run `make fast meteor-testapp-spk` and
then `make -C rust-shell test-upgrade-308`. The first run caches a checksum-verified
build-308 bundle. The gate creates a grain in a disposable 308 installation,
migrates MongoDB and runs the current Meteor migrations, then reopens the grain
in standalone Rust. This gate runs separately from `test-all`.


## Run alongside Sandstorm

Prerequisites: Rust/Cargo, the `capnp` schema compiler, Node.js 22 and npm.
From the repository root:

```sh
make -C rust-shell build
make -C rust-shell run
```

Development and test builds keep file and line information for backtraces.
For full debugger support, set `CARGO_PROFILE_DEV_DEBUG=2`.

Open **http://127.0.0.1:6082**. Use that exact origin; WebSocket admission checks
both Host and Origin. Port 6081 is already occupied on the development machine.
The main shell keeps its existing port (the UI links to
`http://sandstorm.localhost:6080` by default, or `RUST_SHELL_MAIN_URL`).
Standalone runs do not change existing service configuration.

Override the loopback listener or static asset directory if needed:

```sh
RUST_SHELL_ADDR=127.0.0.1:7082 make -C rust-shell run
RUST_SHELL_ASSETS=/absolute/path/to/dist make -C rust-shell run
```

Non-loopback binds are rejected. The compiled binary defaults to this checkout's
`frontend/dist`; set `RUST_SHELL_ASSETS` when moving it elsewhere. Stop with Ctrl-C.
Standalone fixture runs make no durable writes or grain lifecycle changes.

## Frontend hot reload against installed Sandstorm

Enable this once in `/opt/sandstorm/sandstorm.conf` alongside `RUST_SHELL_PORT`:

```ini
RUST_SHELL_DEV_PORT=5173
```

Install a bundle containing development-proxy support using the usual command:

```sh
sudo sandstorm update "$PWD/build/dev/packages/sandstorm-0-fast.tar.xz"
```

Then run this from the checkout **on the Sandstorm host** and leave it running:

```sh
make -C rust-shell dev
```

Open the existing Rust-shell HTTPS URL (on this machine,
`https://yertle.sandhost.org:7443`). Svelte, TypeScript, and CSS edits now go through
Vite hot reload. CSS updates preserve the page and component state; structural
component/module changes can remount affected components or trigger a reload.
No bundle rebuild or Sandstorm update is needed for these frontend edits.
Vite's optimized dependencies live in `rust-shell/target/vite`, outside
`node_modules`, so dependency installs do not erase the running server's cache.
Packaging installs npm dependencies only when the package manifests change or its
stamp inside `node_modules` is missing. Tests use separate Vite caches and cannot
invalidate the live development server's module URLs. Vite binds to `127.0.0.1:5173` and refuses to silently choose a different
port. To change the port, set the same `RUST_SHELL_DEV_PORT` in the config and in
the environment when running `make -C rust-shell dev`.

The installed Rust process retains `/auth/*`, `/rpc`, and `/shared-rpc`. Frontend
HTTP and `/__vite_hmr` use a fixed loopback proxy under the same HTTPS origin, so
cookies, sign-in handoff, and iframe origin checks keep working. The proxy strips
cookies and authorization headers, checks the HMR Origin, preserves Vite's
WebSocket-token check, and blocks developer-control routes such as opening an
editor. Vite's filesystem access stays inside the frontend directory. The
isolated `/offer-template.html` and its script remain bundled assets, without
Vite injection. The production CSP remains in place.

If Vite is stopped, frontend pages return a clear 503 with the startup command;
authentication and RPC remain available. Open tabs detect a Vite restart and
reload automatically through its availability-ping protocol. There is no silent fallback to old
production assets. Remove `RUST_SHELL_DEV_PORT` and restart Sandstorm to return
to the bundled frontend. Development mode is opt-in; normal installations do not
proxy anything to Vite.

This loop covers frontend edits. Rust, Cap'n Proto schema, Meteor bridge, C++
gateway, and isolated offer-template changes still use the build/update workflow.
Run the normal tests and build a bundle at integration checkpoints. For the
focused hot-reload and authenticated-development checks:

```sh
cd rust-shell/frontend
node --test tests/dev.test.mjs
node --test --test-name-pattern='Vite sign-in' tests/auth.test.mjs
```

## Install alongside the main shell, with HTTPS

The repository's `make fast` now includes a release build of the Rust server and
its static assets. To omit it, configure CMake with
`-DSANDSTORM_BUILD_RUST_SHELL=OFF`. Packaging does not enable the service by itself.
The C++ fixture is test-only and is not included in the installed service.

For an existing `/opt/sandstorm` installation:

```sh
make fast
sudo sandstorm update "$PWD/build/dev/packages/sandstorm-0-fast.tar.xz"
```

Use the normal updater; there is no separate Rust-shell installer. Updates preserve
`sandstorm.conf`. Restart or update Sandstorm after changing it.

For local development, run standalone Rust on the main HTTP port with
`HTTPS_PORT` and `RUST_SHELL_PORT` unset. Keep the listener on loopback and
use a localhost origin so the browser accepts the shell's Secure cookies.

```ini
RUST_SHELL_ONLY=true
BIND_IP=127.0.0.1
PORT=6080
BASE_URL=http://sandstorm.localhost:6080
WILDCARD_HOST=*.sandstorm.localhost:6080
```

For an HTTPS installation, you can enable a secondary Rust listener. For this development machine, use `100.89.147.5` as the
bind address to reach **https://yertle.sandhost.org:7443** over Tailscale.
For a loopback-only listener:

```ini
RUST_SHELL_PORT=7443
RUST_SHELL_BIND_IP=127.0.0.1
```

`RUST_SHELL_BIND_IP` defaults to the existing `BIND_IP` when omitted. The port
must differ from the main HTTP/HTTPS, Mongo, and SMTP ports. `HTTPS_PORT` and an
HTTPS `BASE_URL` are required. The secondary origin uses the `BASE_URL` hostname
with the new port, so the existing hostname certificate covers it.

For a fresh installation, pass `-r HTTPS_PORT` to `install.sh` to select standalone
mode before the server first starts. On an existing installation with working HTTPS, `RUST_SHELL_ONLY=yes`
starts Rust at `BASE_URL` and keeps Meteor stopped across restarts. An existing
`RUST_SHELL_PORT` temporarily redirects bookmarks to the primary origin.
Omitting the secondary port also works. A standalone installation initializes its
Mongo replica set and service account with the Rust driver. The
`test-standalone-bootstrap` target starts a new installation with both `node`
and `mongosh` removed and exercises recovery across credential publication.
Before serving requests, Rust establishes the database indexes for sign-in,
grain ownership and sharing. On a fresh database it installs the initial server,
mail, application catalog and network settings transactionally. It also applies
migration 43 for the default app source URLs, 44 for mail quotas and 45 for
revoked API discovery records. Custom app source URLs are preserved.
For an older installation, run the existing shell through migration 42 before
enabling standalone mode. To supply your own HTTPS credentials, run
`sandstorm install-certificate fullchain.pem private-key.pem` on the host. The
key must be unencrypted and the certificate must cover the shell and wildcard
domains. The gateway picks up the change without a restart. With HTTPS ready,
run `sandstorm admin-token` and open its link in the browser within 15 minutes.
Begin setup to exchange the link for a 24-hour setup session. Configure a sign-in
provider or use one already enabled, sign in, then confirm the displayed account
to grant administrator access. The grant consumes the setup session. If the
exchange is interrupted, generate a new link.

Open the account menu and choose **Administration** to manage a standalone
installation at `/admin`. The dashboard includes sign-in providers, SMTP, TLS
certificates, default apps, network capabilities, organization membership,
appearance, maintenance notices, usage statistics and the server log. The
browser uses the signed-in shell session. Each privileged operation checks the
current administrator role on the server. Certificate keys and saved login,
mail and DNS credentials stay on the server.

Grain owners can choose **Open debug log** in the grain toolbar to view the
log below the toolbar. The viewer shows the supervisor's last 8 KiB and follows
new output. While the viewer is open, the shell sends a keep-alive every
minute so a quiet grain stays running. Scrolling up pauses automatic
scrolling. Press Escape, click outside the panel, or choose **Close debug log**
to release the watcher. Choose **Pop out debug log** to move the viewer to
a separate window. Reloading `/grainlog/:grainId` reopens the same log. The
owner-authorized response includes the percent-encoded title in
`Sandstorm-Grain-Title` for grains outside the initial list. Reconnecting the
shell preserves a healthy log stream and its scroll position. Losing ownership
or signing out ends the stream.

Users can select **Account → Delete my account** and type “delete my account”
to schedule deletion. Sandstorm signs them out immediately. Signing in again
within seven days cancels voluntary deletion. The server sends confirmation
to the user's verified primary address when available and includes optional
feedback only in the notices to administrators. Organization members must ask
an administrator to delete their account. Membership uses login credentials
only. An active billing relationship must be retired before suspension.

Administrators can suspend an account immediately or schedule deletion after
seven days. Reactivating the account cancels a pending deletion until the
cleanup worker claims it. Cleanup waits for the backend to delete owned grains
before removing the account. Credentials shared with another account survive.

Under **Administration → Sign-in methods**, **Sign out users** ends all Sandstorm
sessions for accounts with that login method, including the administrator’s
own account if it matches. This works even for disabled providers. A credential
linked only for identification does not qualify. Users stay signed in at the
external provider and can sign back in through any enabled login method.

An administrator can open **Account → Manage users** to search accounts by name,
handle or exact ID and change another active account’s direct grant. Removing a
direct grant preserves independent organization and server-wide access.

An administrator can open **Account → Invite users** (`/admin/users/invite`) to create a single-use
server invitation or email individual links using the configured mail relay. Its recipient can sign in at the link and accept it to install
apps and create grains. Existing non-billing signup links also work, including
their quota and signup metadata. The isolated `rust-only` recovery case
checks sign-in, grain access, and restart in this configuration. A registered
standalone domain opens its published grain anonymously when guests are allowed.
Visitors can sign in on the primary Sandstorm origin and explicitly share their
identity with that grain. Signing out on the custom domain ends those sessions
and preserves the primary login.

In this mode the existing gateway also terminates SMTP STARTTLS and forwards
mail to Rust over a private Unix socket. The standalone and Meteor receivers
resolve each SMTP recipient to its grain and owner at RCPT time. An unknown mailbox gets
550. A temporary lookup failure or paused mailbox gets 451. Other accepted
recipients can still receive the message. The receiver returns 250 after Mongo
durably stores the message and a job for each distinct recipient. Both shells
can resume the queue after restart or a change of mode. Delivery workers retry
recipients independently. If a grain receives the message but its acknowledgment
is lost, that recipient can receive another copy.

Rust spools DATA to disk and bounds concurrent MIME conversion. The unstuffed
message is limited to 64 MiB. The encoded message also reserves space for
the RPC envelope. An oversized message gets 552.

In primary-shell mode Rust maintains the installation's managed DNS address.
It uses the existing Sandhost webkey and signing key, or the legacy Sandcats UDP
check and client certificate. The `managed-dns` recovery case verifies a signed
address update against a local HTTPS provider with the bundled Node binary removed.

The local `sandstorm create-acme-account` command registers an account with
the configured HTTPS directory and stores the signing key in the existing Mongo
account record. For a managed hostname, `sandstorm renew-certificate` places a
DNS-01 order for the wildcard and primary hostname, then rotates the gateway key
after checking the returned certificate. Rust watches the certificate in Mongo and
renews two-thirds of the way through its validity period, using the last 90 days
for longer-lived certificates. For other domains, configure the DNS provider
through the local CLI, for example `sandstorm configure-acme-challenge cloudflare
'{"token":"…"}'`. This command stores provider credentials in the installation's
private settings. Supply a token with DNS edit and zone read access. Standalone
renewal supports the bundled Cloudflare, deSEC, DigitalOcean, DNSimple, DuckDNS,
Gandi LiveDNS, Google Cloud DNS, GoDaddy, Namecheap, Name.com, PowerDNS, Route 53
and Vultr providers. The provider names and JSON option keys match the legacy CLI.
Route 53 takes `accessKeyId` and `secretAccessKey`, plus optional `region`,
`sessionToken` and `hostedZoneId`. Gandi requires a personal access token.
PowerDNS takes an HTTPS server URL ending in `/api/v1/servers/<server>`.
DuckDNS accepts a custom HTTPS endpoint. Other hosted providers use their
official API endpoints. A renewal waits for the challenge TXT value to become
visible through the installation's DNS resolver before notifying the CA.

**TLS terminates in Sandstorm's gateway.** Both HTTPS listeners share the existing
`GatewayTlsManager`, including its live certificate-update subscription. In
dual-shell mode Meteor owns ACME. Rust supplies persisted keys through the mode-0600
`/var/sandstorm/socket/rust-shell-tls` RPC socket. The gateway reconnects after Rust
restarts and rejects malformed replacements without discarding its working context.
There is no plaintext fallback on the secondary port. WebSockets use `wss:`.

The gateway proxies HTTP and WebSockets to a mode-0600 Unix socket at
`/var/sandstorm/socket/rust-shell-http` inside Sandstorm's chroot. The Rust process
runs as `SERVER_USER`, with unrelated inherited descriptors closed. Sandstorm's
monitor starts, restarts, and stops it independently of Meteor. `RUST_SHELL_SOCKET`,
`RUST_SHELL_ORIGIN`, `RUST_SHELL_ASSETS`, and `RUST_SHELL_MAIN_URL` are supplied by
the monitor. Incoming WebSocket Host and Origin must match that configured HTTPS
origin; arbitrary forwarded-header values do not establish trust.

To disable it, remove the two `RUST_SHELL_*` config entries and restart Sandstorm.
Remove those entries before rolling back to a bundle without this feature.

### Real notifications and sign-in

Choose **Sign in with Sandstorm**, then confirm your account in the main shell.
Meteor issues a one-use, 60-second grant bound to the browser's sign-in nonce.
Meteor stores the grant hash in the unpublished `rustShellLoginGrants` collection.
The form posts the code to Rust. Rust consumes it once, checks the original
account and login token, and replaces the linked session in a Mongo transaction. The browser receives a Secure, HttpOnly, SameSite=Lax session cookie;
Meteor resume tokens never cross the bridge. Sessions expire with the source login (normally 90 days from sign-in) and
are revalidated against the original Meteor login token on every native read
and every remaining bridge call.
Logging out that source session or suspending the account revokes access.
**Switch account** repeats the handoff and revokes the previous linked session.
Changing accounts elsewhere without revoking that login does not implicitly
change the Rust shell's selected account. **Disconnect** revokes the Rust session.
Linked sessions survive Meteor restarts and `sandstorm update`. A server-only,
unpublished `rustShellLinkedSessions` Mongo collection stores the SHA-256 hash of
the random bearer token, the account ID, the original Meteor login-token hash,
and a fixed expiry. It never stores the raw bearer or Meteor resume token. Meteor authorizes the handoff on the signed-in DDP connection. Rust mints the
linked session and validates it directly against Mongo. Expiry is enforced on reads, with
periodic pruning and a TTL index for cleanup. Restart does not extend the original login deadline. Disconnect and account switching remove the persisted link; source logout
and suspension invalidate it on the next authorization check. Database outages
fail requests without deleting otherwise valid links.

Ordinary reloads retain the cookie. The HTTPS regression recreates the bridge over a shared store while
a grain and chooser are open, verifies waiting/recovery with the same cookie,
and verifies that neither UI operation is replayed. The real Mongo regression
checks bridge recreation, durable disconnect, and source-token revocation.

A Mongo outage preserves the login cookie while the frontend waits and retries.
A Meteor bridge outage affects unported operations, but native list reads and
logout remain available.

Installed mode reads up to 100 of the account's newest real notifications, with a
total count. The shared Mongo change stream wakes native reads when notifications,
owned/shared grain titles, referenced sender names, or account authority change. Rust pushes changed snapshots
over Cap'n Proto. Ordinary dismissal and mark-read operations use native Mongo
transactions. Dismissing ongoing activity queues wake lock cancellation.
Dismissing an app update schedules unused package cleanup for each app in
the notice. Run `make -C rust-shell test-recovery RUST_RECOVERY_CASE=notifications`
to verify sender visibility, dismissal and multi-app cleanup with Meteor paused.
Dismiss and mark-as-read use the scoped `NotificationHandle`, returning typed
`Result(Empty)` failures. The root `Shell.markAllRead` explicitly marks the whole
account; an empty notice selector cannot select all notices. Foreign/missing
single-notice reads remain harmless no-ops, as in Meteor, while dismissal retains
canonical ownership checks. Handles are released on completion, timeout, or
connection change. Expected failures display their safe application message;
transport failures display an uncertain-outcome message and are never replayed.
The former root `dismissReal` and ID-taking `markRead` methods are removed.

Opening a notification marks only that account’s selected notice as read; the
explicit mark-all action remains separate. Rows share date and action columns,
so longer cancellation buttons do not shift the dates.
Grain activity links open in the Rust shell, preserving the app path, query, and
fragment; app-update links open the native installer. Usage-statistics choices,
referral details, and account-identity notices open native dialogs. Each dialog
owns a typed `NotificationHandle`; reads return a statistics/referrals/identity
union. Reporting preference preserves the distinction between unset and disabled.
Saving statistics preferences is an explicit typed method. Every operation
rechecks notice ownership/type; statistics operations also recheck current
administrator authority. Dismissing
a notice invalidates subsequent operations through retained handles. Expected
denials use structured results; transport failures never trigger mutation replay.
The formatted statistics sample is display text, not an encoded RPC response. Statistics
reads and writes require current administrator authority; the fixed reportStats
setting and notice cleanup match the legacy admin UI. Referral projections include
only the current account’s pending/completed names and avatars.

These dialogs now read directly through `repository/notification_details.rs`.
Statistics reads require an owned statistics notice and current administrator
status, checked again before returning the preview. Reporting writes atomically
update `settings.reportStats` and remove all reporting-choice notices, using the
same transaction guard as profile writes. Concurrent administrator demotion,
source-token revocation, or logout prevents a stale-authority commit. Retained
handles cannot save again after their notice is removed. Statistics collection
and delivery remain owned by Meteor; Rust only previews the latest stored report
and changes the existing preference. Referral enablement comes from the same
supervisor configuration as Meteor's public quota/referral flag, not the separate
Mongo quota setting. The production notification-details bridge handler has been
removed; the bridge protocol adapter remains only for isolated fixtures.
Other unsupported destinations retain an explicit main-shell link. Native paths are
projected separately from legacy URLs and validated to stay within the specified
grain route. Following a notification does not grant grain access: normal session
authorization still applies. Shared-grain titles use the recipient's token metadata
and the same upstream-title/personal-rename helper as the main UI; revoked tokens
are excluded. Sender names are fetched only for accounts referenced by the
recipient's own notifications. Title changes, token changes, and referenced sender
renames wake the projection. Anonymous activity has an explicit label. Ongoing
notifications preserve the app-provided message and confirm cancellation before stopping activity.
User avatars appear in the account menu, notification senders, sharing recipients,
referral lists, and shared-link identity choices. URLs come only from users already
visible to each account-scoped projection. The topbar and notification sender
pictures update through Mongo observation; anonymous senders expose no picture.
A shared avatar component supplies initials or a generic user icon when an image
is absent or fails to load. App icons and localized notification copy remain to be ported.
There is no test-notification button in this mode. Standalone runs without
`RUST_SHELL_BRIDGE_SOCKET` retain the isolated fixture UI.

The private bridge uses JSON HTTP over a Unix socket for sign-in, grain sessions,
and unported commands. It never
accepts browser-provided account IDs or Mongo selectors. Browser RPC remains
Cap'n Proto. Authentication failures close active RPC connections and clear old
UI state on reconnect. While idle, authority is checked every second without
rebuilding notification projections; account changes also wake the request.

Native reads subscribe to the shared database change stream before projecting
data. A content hash detects material changes; the notification channel retains
invalidations during a read without accumulating a per-client event queue. Every
returned projection is reauthorized. Cancellation drops the receiver. Stream
failure closes subscriptions; reconnect obtains a fresh snapshot. This is
ephemeral observation, not durable replay. The old HTTP long-poll adapter is used
only by bridge fixtures when no native repository is configured.

### Native notification mutations

Mark one read, mark all read, and ordinary dismissal use typed repository methods
and the native write transaction. An empty individual ID is rejected; it cannot
become an account-wide update. Missing or foreign individual reads are no-ops;
dismissal retains the existing not-found/ownership errors. Mark-all covers the
whole account, including notices outside the visible page.

Ongoing activity cancellation and app-update dismissal still delegate to Meteor:
they release persistent capabilities or clean up unused packages. The native
transaction leaves these records untouched and ends before invoking that owner.
An unavailable bridge never turns cleanup into a bare deletion. Notification
details and statistics-reporting preferences also remain on their existing path.

Before committing any native mutation, the transaction touches the account's
internal `rustShellWriteRevision` counter. This makes upstream token revocation,
suspension, and account removal conflict with writes to other collections too.
The linked-session counter separately serializes against logout. Neither counter
extends session expiry or changes the profile version. Change streams deliver
read-state/deletion updates to all connected native views.

### Grain lists

The **Grains** page uses an authenticated query subscription. Mongo combines owned
and shared grains, filters by title/app/ownership/trash, and sorts before paging
100 rows at a time. The root menu uses the same combined query. Recipient tokens
are deduplicated before paging; the oldest token supplies the recipient title
and the latest usage time determines ordering. Self-shares are suppressed even
for owned grains in the trash. Suspended and directly revoked records are excluded.

Clicking a grain opens it in the native shell; the leased app session is still
created through Meteor. Account switching, logout, and subscription failures
clear the old projection. App names come from packages for owned grains and
recipient metadata for shares.

Shared entries use recipient token metadata for display names and upstream
owner titles, matching the main shell’s title helper. Menu presence does not grant
access or resolve every upstream sharing-chain requirement: the main shell checks
those when opening the link. No privileged backend capabilities cross the API.
Mongo observation covers title, usage, trash, ownership, suspension, and token
changes. Account switching, disconnect, and logout clear both projections.

### Account profile

The **Account** page (`/account`) reads and edits display name, handle, and
pronouns for the linked account. Entering the page reads current values. The live
snapshot includes a version of the displayed profile fields; edits in another tab
or the legacy shell show “The profile was updated by someone else.” with a
**Refresh** button. Values and unsaved drafts remain untouched until Refresh is
chosen. Own saves and picture uploads acknowledge their returned version.
The page displays and uploads avatars through Rust. Choose a PNG or JPEG and
explicitly upload it. The browser center-crops to 512×512, flattens transparency
onto white, and encodes JPEG at 85% quality, reducing quality if necessary to meet
the existing 64 KiB server limit. The local thumbnail previews the exact upload
bytes; Cancel discards the selection. Errors and success messages appear beside
the image controls.

`Account.readProfile` and `Account.updateProfile` use typed repository methods.
Only name, handle, and pronoun are writable; handle/pronoun validation and signup
completion match the existing shell. Other fields remain untouched. The shared
profile-version calculation still uses the canonical static-host URL so both
shells agree on changes, while native display uses Rust image URLs and inline
identicons. Reads are reauthorized before returning.

`Account.preparePictureUpload` returns an account-bound same-origin URL. POST
sends the session cookie; Rust checks Origin, the selected account, and current
authority before writing. Request bodies are drained for the gateway, with at
most 64 KiB buffered even on rejection. Switching accounts
cannot redirect an upload into the new account. There is no native upload token
or credential surviving logout. Image signatures and the existing 64 KiB limit
are checked server-side. `/profile-picture/:id` serves only PNG/JPEG static assets
(including existing gzip-encoded images), with immutable caching and nosniff.
Like the legacy static host, these image IDs are public, not account capabilities.

`/image-assets/:id` serves referenced PNG, JPEG, and SVG assets from Mongo for app
and grain icons, including anonymous shared-grain viewers. Native projections and
Rust-specific bridge projections use this path; the legacy shell keeps its static
host. Avatar and icon reads share `repository/assets.rs`, with SVG allowed only
for icons. Unknown MIME types/encodings, missing content, and unreferenced assets
are rejected. Both image routes use immutable caching, nosniff, and a restrictive
CSP with `sandbox`, so direct SVG navigation cannot execute scripts or acquire the
shell's origin. No arbitrary static files or HTML are exposed.

The installed recovery test uses uncached gzip SVG icons with Meteor suspended:
app/grain images render, anonymous reads succeed, and direct SVG navigation cannot
execute a script or read cookies. It also checks HTML rejection and the avatar
route's exclusion of SVG.

`repository/writes.rs` defines the native transaction boundary. Touching the
linked-session record serializes writes against logout; the user write detects
concurrent token revocation, suspension, or profile changes. Native updates are
not automatically replayed. Avatar reference increments, the profile pointer,
and old-reference cleanup commit together, preserving the existing `staticAssets`
format and hash algorithm. Rejected authorization explicitly aborts its
transaction before returning. Known validation failures have safe messages;
transport/commit failures leave the outcome uncertain. No schema migration or new
dependency is needed.

The profile service owns request lifetimes and save outcomes across route changes.
Disconnect clears account data; an unconfirmed save displays an explicit warning
and is never replayed. Late reads cannot overwrite a save or a different account.
The displayed connected name updates after a successful save or profile refresh.
This is not full account-settings parity or conflict resolution: saves
retain the main shell's last-write-wins behavior.

### Native account credentials and sign-in

The account page lists linked login methods and verified email addresses, supports
primary-email selection, email-code verification, GitHub/Google/OIDC/SAML linking, and credential
removal/login toggles. Mutations are account-scoped and serialized; removing the
last login method is rejected. Credential-array updates compare the authorized
arrays to reject concurrent changes. Email codes are consumed atomically and
checked for expiry at consumption, using the same stored code format as the Meteor UI.

`/login` offers enabled development accounts, email codes, LDAP, GitHub, Google, OpenID Connect, and SAML.
Rust publishes sessions for all supported sign-in methods. Refresh the identity provider's
copy of Sandstorm's service-provider metadata or register the Rust shell's HTTPS origin plus `/auth/saml/callback` as an additional HTTP-POST assertion consumer
URL in your identity provider. Keep the existing service-provider entity ID and IdP
signing certificate. The legacy shell continues using its own registered URL.
Starting sign-in refreshes the flow cookie, including on an idle login page.
OAuth and SAML attempts have a five-minute lifetime with active expiry. Popup cleanup
uses its own short-lived signal so leaving the page does not cancel cancellation.
Native OAuth IDs remain recognizable after consumption, cancellation, or restart;
late callbacks discard their credentials and return HTTP 410 instead of invoking
Meteor's browser credential-delivery handler.

GitHub, Google, and OIDC use their existing configured callback URLs. An expiring, server-side
request map binds each flow to its provider and Rust sign-in cookie, linked account, or provider
session. Only those state tokens use the Rust callback adapter; other OAuth flows
retain Meteor's handler. The callback retains the OAuth secret on the server and
redirects its popup to `/oauth-complete`. The opener polls for completion; secrets
never pass through postMessage, query strings, or localStorage. Cancellation and
completion consume the request. Provider configuration is reused without changing
provider callback registration. OIDC builds authorization URLs directly in Rust
from the administrator-configured discovery metadata, client authentication, and
requested scopes. Its popup destination is server-selected; HTTP endpoints remain supported
for providers configured that way in Meteor. An explicit main-shell sign-in link
remains available for reusing an existing session. Email sign-in messages now link directly to the Rust sign-in page;
the code can be entered directly in the native form.

Rust validates SAML bearer assertions against the configured IdP certificate using
the strict RSA-SHA2 XML signature profile (RSA keys of at least 2048 bits).
It checks audience, recipient, request correlation and validity. After the IdP
posts the response, a same-origin redirect presents both a one-use callback
receipt and the initiating sign-in or account session cookie. Only then can the
opener finish. The earliest signed `SessionNotOnOrAfter` caps the local session.

Native credentials identify a principal by issuer, NameID, format and qualifiers.
To migrate an existing unscoped Meteor credential, sign in to the original account
using another method or connect an existing main-shell session, then link SAML
from account settings. This proves control of both the account and the scoped
identity before native SAML can open that account.

### SAML single logout

Set the IdP's HTTPS logout URL in the existing SAML provider settings. Provision a
dedicated RSA signing key and X.509 certificate for Sandstorm in the private Mongo
collection `rustShellSamlKeys`. The document has `_id: "signing"`, a PEM-encoded
unencrypted `privateKey`, and its matching PEM-encoded `certificate`. Keep the
private key in server-only storage and backups. The signer validates the key and
certificate together. Only the public certificate appears in metadata. With the pair in
`sp-key.pem` and `sp-cert.pem`, run the following from their directory. It passes
the key to the database on standard input.

```sh
python3 - <<'PEM' | sudo sandstorm mongo
import json
from pathlib import Path
pair = {field: Path(path).read_text() for field, path in
        [("privateKey", "sp-key.pem"), ("certificate", "sp-cert.pem")]}
print('db.rustShellSamlKeys.updateOne({_id:"signing"}, {$set:' +
      json.dumps(pair) + '}, {upsert:true})')
PEM
```

The provider setup page links to `/auth/saml/metadata` on the Rust origin. This
public endpoint works before SAML is enabled and while Meteor is offline. It
lists the native callback as the default in standalone mode. With both shells
enabled it lists both assertion consumers with the main shell as the default.
With the signing certificate
and logout URL configured, metadata includes the Rust origin's
`/auth/saml/logout` HTTP-Redirect endpoint and its `/auth/saml/logout/response`
response endpoint. Both outgoing message types carry RSA-SHA256 signatures.
Sandstorm validates the IdP's signed response, its issuer, destination, request
ID, freshness and status. Refresh the metadata on signing certificate rotation.

Local sign-out always revokes the shell session. Only a session established by
SAML initiates provider logout. Its request carries that session's NameID,
qualifiers and session indexes. For provider-initiated logout, Rust revokes the
sessions matching the signed subject and any supplied indexes. A matching
assertion cannot establish a new session before the logout request expires
(`NotOnOrAfter`, or five minutes after issue when omitted).

Lists now have native Previous/Next controls. Grains and notification pages remain
live through independent query-scoped subscriptions, with at most 100 entries per list.
Switching pages cancels the old observation. The native repository reads the selected
page of grains or notifications and watches the collections needed by that list.
If a page observation fails, its rows are cleared and its Retry button starts a
fresh subscription. The root subscription and other open grains stay connected. The notification bell reflects unread entries
across the entire account. Installed actions use bounded pages and app-specific
queries so direct app routes can find actions beyond the first page. Grain search, ownership/app filtering, and sorting happen in Mongo before pagination.
App-gallery search still applies to its displayed page. Concurrent writes may move rows between pages.

### Installed apps and grain creation

On the **Apps** page, open an app and click **New grain** to create and open
a grain immediately. Apps with multiple creation actions show a button for each.
The initial title combines “Untitled”, the app name and the action’s noun phrase,
such as “Untitled Roundcube mailbox”. For older apps, the shell infers the noun
from the action title. Use **Rename grain** to change the title later.

The browser supplies only an action ID and title. Rust resolves the package and
command from the signed-in account’s installed action, checks invitation and quota
policy, and starts the new grain through the backend RPC. The browser receives
the grain ID once the native shell has published it in Mongo.

`Shell.action(key).create(title)` returns `Result(CreatedGrain)` and `GrainSession.rename`
returns `Result(GrainTitle)`. Policy denials carry typed failures and readable
messages. A rejected creation is retained as a distinct account-scoped outcome;
dismissing it allows an explicit new attempt without an unknown-outcome warning.
Rename errors preserve the title editor and do not expose RPC exception details.
Neither mutation retains its former unwrapped result API.

Creation is never automatically retried. A lost response may mean the grain was
created; the UI disables another submission and asks the user to check their
grains. Navigation or disconnect does not delete a grain that already committed.
Creation outcomes are retained in the account-scoped service when leaving and
returning to Apps, including pending, created, rejected, and unknown results. A successful
result offers reopening that grain or explicitly starting another; an unknown
result requires acknowledging that the grain list was checked. A stable opaque
account key from the WebSocket handshake separates accounts with identical names.
This is in-memory state: a full browser reload loses it. It is not durable
idempotency or recovery of a creation result across restart.

The browser suite covers creation, route restoration, and a failed response
without replay. Bridge tests cover admission, cancellation and logout before
commit. The standalone bootstrap test downloads a locally built test app, creates a grain
from its installed action, opens the iframe, and reopens the grain from the list.
Run `make -C rust-shell test-standalone-bootstrap` against a fast bundle.

### Embedded grain UI sessions

**Open here** opens a persistent workspace tab, using the signed-in account's
Sandstorm identity. Meteor checks `mayOpenGrainAsync` and uses the existing
`createSession` path with the configured Rust HTTPS origin as `parentOrigin`.
The normal gateway supplies the app iframe, performs full permissions checks,
and retains its existing revocation observer. Rust never receives `Backend`.
The initialization URL goes only into the iframe and is not persisted in shell
history or storage. The shell CSP permits HTTPS frames; only Meteor's authorized
session response supplies the frame URL.

`Shell.grainView(grainId).open()` returns `Result(OpenedGrain)`: a successful value contains both the
view and its `GrainSession` capability. Expected access denials carry typed
failures and no capability. The UI displays their application message and hides
transport exception details. Late successes release their session; late failures
have nothing to release. Malformed iframe URLs also release the issued session.
Explicit close and capability release end the UI session. Navigation hides
established iframes without unloading them. Each tab has an independent lease
renewed every ten seconds. Closing removes the session record, never the grain.

For native account and shared-link views the browser opts into recovery on
open. The shell holds a per-lease key in memory, separate from the iframe URL.
On transport loss it suspends the mounted frames and releases RPC capabilities.
The gateway lease expires at most 45 seconds after its last renewal. MongoDB
keeps a loaded session record for up to 24 hours from the last successful
load, renewal or recovery. During that window the original shell tab can
request a new lease for the same iframe, including after a server restart.
An inactive record cannot serve requests or renew itself. If the server wakes
with a connected socket and an expired recoverable lease, the failed heartbeat
triggers the same reconnect and access checks. Explicit close deletes the record. Pending opens and Powerbox provider views are not recovered.

Recovery runs the normal open authorization checks. One transaction matches
the retained record, key hash, grain, origin, login and sharing identity. Each
attempt increments a browser-side generation before sending. The server accepts
only higher generations, so a lost reply can be retried with the same key.
The first successful gateway response permanently marks the lease eligible for
recovery even while a later backend connection is waiting for its first response.
Anonymous views remain anonymous. Stale renewals and closes cannot affect the replacement
connection. The browser retains its iframe document only for the same lease
and origin. Login changes, revocation and recovery window expiry require a fresh open.
Bridge-only sessions cannot be reclaimed. Rolling back to a bundle
without this bridge leaves its existing three-minute idle-session cleanup in
charge; it does not stop the grain.

**Rename grain** uses the active `GrainSession` capability and a native authorized
Mongo transaction. Owner renames atomically update the grain and sharing-token
upstream titles. Recipient renames update only that account's saved tokens;
matching the upstream name restores title following. The oldest saved token
remains the title source of truth. Closed capabilities and overlapping renames
are rejected. Opening and renewing the grain lease still use Meteor, but renaming
a live grain no longer calls the production bridge. Mongo tests cover owner,
recipient, reset-to-upstream, account isolation, and invalid-login cases;
the installed recovery test saves a rename while Meteor is paused.

The response updates the active title, including for grains outside the menu
preview. For grains in the loaded menu, observed renames from the main shell or
other tabs update the open grain title too. These updates preserve the iframe
element and session. App-provided page titles remain separate from grain names.
Tests cover owner/shared naming, revocation, cancellation before writing, and
frame continuity across both Rust and legacy title changes.

Each grain exposes `GrainSession.whenClosed()` as a lifetime signal. A failed
renewal invalidates only that lease, removes its iframe, and offers an explicit
reopen; other grains keep their frame state. Renewals run concurrently across the
open grains. Account revocation or transport failure still closes
all account-scoped sessions. Pending lifetime calls do not retain the lease.

Iframe messages require both the exact session origin and the active frame's
source window. The first slice supports display-only `setTitle`, local `setPath`,
and `getGrainTitle` replies with optional `subscribe: true` updates. The app
receives the owner title, never the recipient’s personal alias; title
subscriptions live with the frame. Live updates currently cover grains in the
loaded menu. Sharing requests open a panel in the shell toolbar.
`renderTemplate` uses an isolated shell-origin display (below). Powerbox requests
use the native chooser described below.
This is not full postMessage API parity,
an incognito/sharing-link flow, or live-session restoration across reconnects.

The grain toolbar's **Share** and **Who has access** buttons open the sharing
panel below the selected icon, with the corresponding tab selected.
App `startSharing` and `showConnectionGraph` requests open the same panel
only for the active, account-owned UI session after exact origin/source checks.
Paths and fragments are validated independently of the shell origin. Creating a
link requires an explicit user action; the new webkey is shown only in the trusted
shell, held in component memory until close, and never sent to the embedded app.
Links point at the Rust shell's existing anonymous/identity-aware shared viewer. The viewer
can show the identity choice for owner-issued links and recipient-issued
links while Meteor is offline. Both ordinary UiView webkeys and older bearer
tokens with no stored owner can open in the viewer. The browser identity comes
from the visitor’s anonymous or signed-in choice. The HTTP API uses the token’s
`forSharing` flag for its own identity policy. Rust checks the parent chain, sharer access, and guest
policy in one Mongo snapshot. If a link or its ancestors require named accounts
to be server admins, Rust checks every required account in that same snapshot
on preview, open, and renewal. For `tokenValid` requirements on non-grain
tokens, Rust follows parent tokens and nested requirements in that snapshot.
Missing, revoked, suspended, or circular dependencies invalidate the link.
For account-based `permissionsHeld` requirements, Rust can prove access from
ownership of the referenced grain. Every requested permission must exist in
that grain’s cached view info. On legacy public grains, Rust also recognizes
the default role for non-owner accounts, including on grains that predate the
`private` field. For token-based checks, Rust follows the webkey chain and proves
the issuer holds the requested permissions. Each grant must allow every requested bit after applying its role and
permission overrides. On private grains, direct grants and saved owner-issued
links can jointly satisfy an account requirement. A saved link contributes only
the permissions allowed by the recipient grant and every ancestor.

For all three paths, Rust checks admin membership and follows
`tokenValid` dependencies on non-grain tokens and grain grants, including their parents and nested dependencies,
in the same Mongo snapshot. A failed condition on one recipient grant leaves
independent grants available. Nested `permissionsHeld` conditions can reference accounts
or webkeys on other grains. Rust checks each prerequisite in the same snapshot
and counts a conditional grant only once its prerequisites have an independent
proof. Circular requirements alone confer no access. Token validity and grain
permissions are checked independently when the same token serves both roles.
Rust checks both `expires` and `expiresIfUnused` on grants and token
dependencies without consuming the link. The gateway watches the tokens in an
active proof and invalidates it when a deadline passes, even without a database
write. An object capability can satisfy `tokenValid`, including through a saved child.
The gateway observes its validity metadata for revocation and expiration. Only
UiView grants contribute grain permissions. Rust can follow a UiView saved by a grain
as an ancestor or a permission prerequisite. Opening a link by URL still requires a bearer token.
Previewing preserves unused-link expiration.
For a recipient-issued link, Rust proves the issuing account still has basic
access, using the same account-grant evaluator. The session uses the sharer’s
title and credits referrals to the sharer. Storage accounting still uses the
grain owner. For multi-hop reshares on private grains, Rust follows recipient grants back
to the grain owner. It intersects permissions at each hop and combines rights
from independent paths. A cycle alone cannot establish even basic access.
For anonymous opens of these links, Rust checks the link chain and
guest policy and inserts a webkey-bound session in one Mongo transaction. The
gateway independently checks the link before serving app content. Rust renews the anonymous lease and records grain activity after checking the
link chain and guest policy again. Quota-enabled renewals query the C++ backend for the owner’s storage usage
in the background. Concurrent refreshes for the same owner share one query.
The single-machine backend reports storage measurement as unimplemented, so
Rust preserves the stored value and skips further queries until restart.
On referral-enabled installations, the same transaction that issues a shared
session completes the sharer’s pending referral and credits the referring
account once. Previews and denied opens leave the referral pending.

When a visitor chooses **Open as**, Rust validates the linked login and assigns
the grain-specific identity in the issuance transaction. The session retains
the webkey hash, including when the visitor owns the grain. Rust owns preview, issue, renewal, readiness, and close for every shared link.
A missing grant or an unproven requirement denies access. Child grants derive authority
from their parent; only a root grant derives authority from its issuing account.
Powerbox, frontend, and grain-owned UiViews can contribute token permissions.
The gateway independently authorizes app traffic and observes revocation.

`GrainSession.sharing()` returns a grain-scoped `Sharing` capability. On owner and
signed-in recipient sessions, Rust serves `read`, `create`, `edit`, and `revoke` directly from MongoDB.
Each mutation checks the linked account, open lease, and current sharing authority
in the transaction that writes the grant. Label-only edits preserve custom
permissions. Revocation sets the existing token’s `revoked` flag, which the
recipient permission observers already watch. Recipients see downstream grants
and can edit or revoke their own direct grants. New links derive authority from
the issuing account, so upstream role changes and revocation apply on use. After
an uncertain write, the dialog asks the user to inspect existing links before retrying.

The dialog supports labels, roles, copy, and confirmed revocation of the current
account's root sharing links and direct user grants. The access view projects the
canonical downstream graph, including link-derived recipients, without exporting
raw database documents. Other accounts' grants and child tokens are read-only;
revoking a source link explicitly warns that downstream recipients are affected.
This does not implement selective revocation of a person who can reuse a webkey.
Metadata loads on open, after mutations, and with **Refresh sharing**; it is not a
live subscription. Responses include the full visible grant graph and role definitions.
The main Meteor shell retains its own sharing route; the Rust UI uses the typed
Sharing capability. Public `SharedSession` capabilities still expose only `close`.

Validation includes capability release, close/reopen, late creation cancellation,
source-login revocation, logout with an active iframe, lease renewal/expiry,
iframe continuity during notification updates, forged messages, and Rust crash/
restart against an independent test grain host. `rust-shell/frontend/tests/installed-grain.mjs`
opens the real Sandstorm test app through owned and shared UI sessions, verifies
keepalive and cleanup, revokes sharing while the iframe is active, checks that
subsequent gateway requests fail, and reopens as the owner. That test exercises
the real Meteor/C++ gateway with the main-shell parent origin; the browser/Rust
integration test exercises the secondary HTTPS origin with an isolated adapter.
The user confirmed grain opening on the deployed secondary HTTPS origin on yertle.
The user also confirmed the Powerbox handoff and Davros API templates on yertle.

### URL navigation

The shell has `/notifications`, `/grains`, `/apps`, and `/grain/<id>/<app-path>` routes.
Shared links (`/shared/<token>/<app-path>`) use a separate public SharedShell RPC
bootstrap. Anonymous visitors can open the link when guest policy permits it.
Signed-in recipients of a new sharing link can open anonymously or reveal their
identity. They can also return to this choice from an anonymous session.

Choosing **Open as** redeems an attributed sharing link through the authenticated
shell before starting the app. The recipient grant records the app identity and
retains the parent link so upstream restrictions and revocation still apply.
The shell replaces the shared URL with the account grain URL, preserving the app
path. The owner, the link creator and anyone who already redeemed this exact
link go straight to the account view. Other links still ask for a choice.

Anonymous sessions, standalone domains and links that cannot be redeemed stay
in the shared viewer with the link's permissions. Shared views can stay mounted
in background sidebar tabs. The shared interface can inspect links and manage
its own session. It cannot read account notifications, profile or grains, or
create API tokens.
Rename, sharing management, Powerbox and API-template issuance remain unavailable
through the guest interface.
Shared viewers have no connection-count quota. Unopened
connections expire after 30 seconds for guests or 120 seconds after a validated
sign-in. Active sessions renew their 45-second lease every ten seconds.
After successful renewals, account and shared tabs periodically ping the
running supervisor so idle WebSockets can stay connected. These pings stop
when the lease closes or loses access and never start a stopped grain.

Sidebar navigation and opening/closing grains participate in browser history;
Back/Forward selects an existing tab or opens a new authorized session. Background
`setPath` messages update that tab’s link without changing the selected route. Valid
app `setPath` messages replace the current route, including query and fragment,
without replacing the iframe. Origin and source-window checks still apply.

Reloading or following a bookmark opens a fresh, authorized UI session at the
requested app path. The URL contains the grain ID and app path, never a UI session
ID or shell bearer token. Direct links do not depend on membership in the bounded
grain menu; Meteor checks access and supplies the account-scoped grain title.
Only explicit SPA routes serve the frontend index; unknown API and asset paths
remain errors. Invalid app paths cannot navigate to another origin.

A transient connection failure preserves the route and attempts to resume
existing native sessions. If that fails, use **Reopen grain** or reload to
start a fresh session. Returning from the main
shell's sign-in handoff restores the route from a short-lived, tab-local record;
only validated shell paths are accepted. Powerbox operations and API-token
issuance are never replayed by the router.

Browser coverage includes page and app-path reload, fresh session IDs, history
navigation, direct links beyond the menu, denied grain access, login return paths,
and navigation away during an in-flight grain opening.

### Home Screen installation

Choose **Install Sandstorm** from the account menu, or open a grain and choose
**Pin to home screen** to create a shortcut using the grain title. Both actions
load the locally bundled `@khmyznikov/pwa-install` component on demand. It uses the browser's
install prompt where available and shows instructions on Apple devices.
The grain installation tab displays inline instructions and offers an Install
button when a native prompt is available. It declares the grain's icon, name
and launch URL on first load. Shortcuts use the package's `appGrid` artwork
(preferring the 2× PNG when provided), falling back to the toolbar icon and
then the Sandstorm logo. The service worker keeps the manifest in memory
for up to five minutes. If the worker restarts or the
link expires, opening the link takes you to the grain. Shared-link views do
not offer pinning.

Installed grains launch at `/grain/<id>/` using the normal shell session cookie.
If the browser did not copy a valid session, the grain page offers sign-in.
For email sign-in, enter the code in the installed app. The email link may
open a separate browser session.

The worker does not cache shell or grain content. On network failure, shell
navigations show a retry page that reloads the original URL when connectivity
returns. An open shell also checks for pending connection retries on resume.

### Native Powerbox chooser

An embedded app's `powerboxRequest` opens a native Bits UI dialog after exact
iframe origin/source validation. It offers a searchable list of matching grains
and built-in capabilities. Users can grant a UiView with selected permissions,
open a provider app inside the dialog to choose an object, use an existing
verified email/network capability, or enter an HTTP(S) URL. New email verification
and GitHub/Google OAuth authorization are also native. Provider
iframes can request nested native Powerbox choosers.
Each child is bound to its provider session, not the outer requesting grain;
closing a parent closes its children. Payment source requests on billing-enabled servers offer **Choose payment card in main shell** to select or add a card. Disabled OAuth
and email providers explain the required administrator configuration natively.

Identity requests show contact avatars and grant access to the requesting grain
before returning the selected person's identity capability. Role choices omit
obsolete roles and roles that cannot satisfy the requested permissions, preserving
the original role indices. The server selects the account from its private candidate
set and revalidates the role and requesting session before invoking the existing
identity driver. Arbitrary HTTP(S) URLs use the typed URL selection, including the
existing driver's basic/bearer credentials encoded in the URL; the input is cleared
on submission.

OAuth candidates carry a typed provider; selection supplies only the candidate key.
The server owns the target API URL and requested scopes. Google uses the same
email scope, offline access, and consent prompt as the Meteor chooser, so the
existing HTTP capability driver stores a refresh token when available.
Authorization state is isolated to each Powerbox request, including nested
requests. Provider credentials remain server-side, are consumed once by the
driver, and are discarded on cancellation or a failed exchange. The packaged
suite covers GitHub and Google capability issuance, target/session ownership,
provider mismatch, and cancellation with synthetic OAuth responses.


Each chooser request is bound to its account, grain lease, and random request
ID. The picker loads more options as you scroll. Preferred matches come first.
Owned and shared grains appear together in order of the viewer’s last use.
Search matches all words across the option title, app name and details. After
a short pause in typing, the picker searches beyond the first page, continuing
through empty batches. With one confirmed result, Enter selects it.
Rust loads package icons in batches and combines direct UiView and hosted
choices on one card per matching grain. Selecting a grain that can only provide
an object opens its picker immediately. If the request also allows sharing the
whole grain, the user can choose between **Connect grain** with selected
permissions and **Choose from app**.
When the user selects a card, Rust rechecks the offered role or provider
advertisement before issuing the grant or opening the provider. Rust offers IP network and interface cards only to
administrators. It rechecks administrator status when issuing the grant and
records the granting account in a persistent `userIsAdmin` requirement.
Rust serves outbound TCP and UDP, including certificate-verified TCP for TLS grants.
Each new connection checks the grant and its ancestors. Stream I/O reuses that
authorization until a Mongo change or a permission deadline requires another check.
Newly saved tokens contain 256 random bits. Mongo records identify the capability type. On restore the backend supplies the supervisor's grain ID over
the private Rust RPC socket. Rust verifies the saved owner and grant requirements
before returning the matching IP capability. A native interface listener owns
its bound socket through the handle returned to the grain. Releasing the handle,
stopping the grain, or losing the grant closes the listener. UDP reply ports
are scoped to the sending peer and expire with the listener. The packaged
`outbound-network` and `inbound-network` cases exercise these paths with Meteor
paused. Set `RUST_RECOVERY_CASE` to either name when running
`make -C rust-shell test-recovery` against a fast bundle and current test-app SPK. With Stripe billing enabled,
administrators can grant a payment acceptor with invoice settings in the Rust
chooser. Payment source requests offer a handoff to the main shell for saved
cards and checkout. Discovery uses the local billing flag and descriptor, without
querying Stripe or Meteor. Payment capabilities still use the Meteor drivers.

For a hosted choice Rust issues a provider lease in a transaction that checks
access to the selected grain and every requesting session in the chain. Once
the choices are displayed, Rust resolves the selected key and returns the
provider iframe URL directly. Nested grain choosers also open directly in Rust. A direct UiView choice creates a grant without opening an iframe or
allocating a provider lease. Each hosted provider has its own session ID and
grain permissions under the same login. Rust starts it
with `UiView.newRequestSession`. The browser waits on its request capability.
Rust watches the provider session for fulfillment and renews the chain when its
lease needs extending. If a reply is lost, the same request can retrieve the
same token again. Acknowledging the token retires the provider and leaves a
receipt for a retried acknowledgment. Cancellation closes nested providers and
revokes unacknowledged results. The browser sends the result to the requesting
frame only while that frame is still current, preserving its rpcId. No
provider `postMessage` can inject a result. The provider closes after completion,
cancellation, expiry, disconnect, or parent-lease revocation. Undelivered tokens
are removed. Rust saves the offered capability to a temporary owner. A Mongo
transaction attaches the permission requirement, transfers ownership, and
publishes the offer or fulfillment together. Only one fulfillment can commit.
Powerbox cleanup expires unpublished tokens. Rust validates the requester seal and
attaches the session permission requirement at claim time. Grain-held UiViews
serve metadata and save new grants in Rust. Metadata reads and saves recheck
the source grant and its ancestors. Restored views inherit their saved parent’s effective
permissions and revocation chain. The gateway evaluates saved permissions
when a human opens the grain. When an app such as Collections offers a grain
view, the shell opens the target in the same workspace. An identified viewer
opens the saved grain, and an anonymous viewer follows a sharing link with
the offered permissions. The original grain stays open in the sidebar.

Rust rejects generic offers outside a provider request before saving the capability.
The chooser omits manual capability link entry.

The native HTTP chooser can issue a grant for a
suggested or user-entered URL. GitHub and Google cards bind the requested API
scopes and the OAuth attempt to the selected option. The callback exchanges the
code server-side and stores the credential encrypted under the grant's sturdy
ref. Rust also serves outbound HTTP claims, including
bearer, basic and refresh-token credentials. Each app request checks the grant
and resolves its host against the server's IP policy. The HTTP client pins the
approved address and returns redirects to the app. Saving a grant encrypts its
credential or parent key with the newly issued sturdy ref. Rust restores and drops grain-owned HTTP, IP, UiView, identity, email verifier,
and verified-email proof tokens through the private backend RPC, including tokens issued by Meteor.
Rust also restores historical grain-owned notification handles. Saving a restored handle creates a child of the presented token.
For a grain-owned supervisor wake-lock callback, Rust checks the grant and asks the running supervisor to match the numeric ID and original token. Re-saving checks the same live supervisor and derives a revocable, grain-owned child. The child shares the original wake lock and its lifetime.
For a payment driver, the backend
delegates restore to the grain’s Meteor core after Rust checks ownership and the grant chain.
A restored email
verifier checks the tab, its verifier restriction, and both grant chains
before disclosing the address. When an app first saves an object, its grain-bound
core sends the object ID, owner and membrane requirements to Rust. Rust stores
them under the hash of a fresh token. Rust also issues frontend-owned wake-lock tokens. The supervisor retains
the live wake lock after the save succeeds. Rust publishes the ongoing notification for the grain owner. Releasing the
app’s handle removes the wake lock and notice. Dismissing the notice from the
Rust shell also calls the app’s cancellation callback. The running supervisor
checks the saved token before cancelling, since a restarted grain can reuse a
numeric wake-lock ID.
When a grain restores a saved Powerbox app object,
Rust validates the token chain and starts the provider supervisor if necessary.
The supervisor restores the app’s object ID. A dedicated backend connection
carries the capability and disconnects when the saved grant is revoked.
Re-saving a restored capability derives from
the presented token so revoking that token also revokes its descendants. Mutations are never replayed automatically. Public shared-grain
capabilities do not expose Powerbox authority.

Run `make -C rust-shell RUST_RECOVERY_CASE=powerbox test-recovery` against a fast
bundle to exercise the hosted provider and read its capability in the requesting app.

The fallback retains its exact origin/window/nonce checks. Tests cover native
UiView and hosted-provider selection, cancellation, duplicate requests, forged
candidate keys, late-result cleanup, lease/account isolation, and the explicit
legacy fallback. The isolated package test fulfills a real app request in a
provider iframe, then redeems and calls the returned capability from the original
requesting app. It also checks UiView/HTTP token ownership and one-shot completion.

### API instruction templates

`renderTemplate` supports text containing `$API_TOKEN`, `$API_HOST`, and
`$GRAIN_TITLE_SLUG`, with `petname`, `roleAssignment`, `forSharing`, color, and
left/right copy buttons. Both issuers validate `unauthenticated` discovery
metadata and use the existing API-host resource format for Davros status and
DAV options. `clientapp` renders a user-clicked desktop connection link using the
main shell's `clientapp-<name>:<protocol>//<host>#<token>` format. Names are
validated and normalized to lowercase; the credential-bearing link remains
inside the trusted display frame and is removed when the offer expires or is
cleared. Display options reuse the same token. HTML is displayed as text.

The scoped `GrainSession.renderTemplate` method takes `TemplateOptions` and
returns `Result(TemplateToken)`. Its role union includes the app-facing
add/remove permission masks; optional typed discovery fields preserve absent
versus empty metadata. No JSON-text RPC or compatibility method remains.
Expected policy errors are typed failures, while transport details stay out of
app-facing replies. The canonical 4 KiB discovery bound remains; token labels
have no additional Rust-shell length limit.

Standalone issuance checks the signed-in account and its grain lease in the
transaction that publishes the webkey and its optional discovery record.
Bridge-backed installations use Meteor's `createNewApiToken` permission path.
Each lease permits one issuance at a time. Unused offers have a renewable
five-minute deadline. Cleanup removes the token and discovery record together. Once admitted,
the API session follows the grant's permission and revocation rules.

The frontend coalesces concurrent requests with identical token options and
memoizes their result for 2.5 minutes, matching the main-shell behavior. This is
necessary for Davros's separate URL, username, and password fields to agree on
the same token-specific API host. Different issuances are queued.
Closing the view clears both records and cache.

The trusted frontend stores the result in tab-local sessionStorage and gives the
app only a random fragment URL to `/offer-template.html`. That document renders
plain text on the Rust shell origin; the app cannot read its DOM or token. Only
this static renderer allows HTTPS framing; the shell itself retains
`frame-ancestors 'none'`. The renderer performs the existing token keepalive,
expires unavailable/revoked offers, and never posts token contents to its parent.
Closing a grain removes only its own stored offers. Shell initialization and
every connection reset clear all leftover offers, even on routes that open no
grain. Opening another workspace tab does not invalidate existing live offers. Direct top-level display is disabled. Clipboard permissions
may require selecting/copying text manually in an embedded app.

Browser tests check placeholder substitution, text-only rendering, origin
isolation, reply contents, and storage cleanup. Lease tests cover repeated issuance
and cancellation during creation; the real-grain test checks canonical token
ownership, expiry, gateway keepalive, and rejection after sharing revocation.
Davros regression coverage checks simultaneous field rendering, shared tokens,
public status/DAV discovery, denial of unlisted paths, and malformed metadata.

### Packaging audit policy

`make-bundle.sh` explicitly invokes `npm audit --omit=dev --audit-level=high`
and treats its nonzero exit as fatal. This is a project-selected build gate,
not npm making ordinary installation warnings fatal. Build helpers such as
`node-gyp` are installed for native rebuilds and then pruned as development
dependencies before the production audit and packaging. The audit gate remains
enabled; the Rust frontend's development-tool advisory below is separate.

## What the spike exercises

- Axum serves the frontend and admits an origin-checked `/rpc` WebSocket.
- The browser receives a connection-local `Shell` capability, never `Backend`.
- `watch(observer)` passes a browser callback capability to Rust and returns a
  subscription capability. Its first full snapshot marks the UI ready.
- Adding/dismissing test notifications changes only this connection's memory.
  Each connection starts with one welcome notification. Other tabs are isolated.
- Updates carry ordered, revisioned list deltas plus current scalar metadata. A slow
  callback gets changes from its last acknowledged state to the latest projection;
  intermediate source changes can coalesce. This is not a durable event log.
- The typed frontend service owns transport, handles, retries and state decoding.
  Components receive plain values. Disconnect clears old state; reconnect uses
  exponential backoff and a fresh authorized snapshot (or fixture). Mutations are never automatically replayed.
- Explicit cancel, capability release and disconnect end subscriptions. A connection
  owns a scope that explicitly cancels its observations on shutdown; a pending
  `whenClosed()` call does not retain the subscription. Multiple summary, query,
  and installation watches can coexist without a per-connection count quota.
- `Subscription.whenClosed()` stays pending while delivery is healthy, resolves
  on explicit cancellation, and rejects if a callback fails or exceeds its
  ten-second deadline. Failure remains observable after cleanup. The frontend
  monitors this capability and reconnects for a fresh authorized snapshot; it
  clears stale state and grain frames without replaying mutations or grain opens.
- An opt-in `interop()` capability forwards to a C++ fixture over a Unix socket.
  Tests cover returned counter capabilities, pipelined calls, reentrant browser
  callbacks, exceptions, streaming, backpressure and resource cleanup.

## C++ interoperability fixture

`make -C rust-shell test` builds and starts the C++ fixture automatically in a
private temporary directory. It requires a C++17 compiler, `pkg-config`, and
Cap'n Proto C++ development headers/libraries (`capnp-rpc`). The validated system
library here is 1.5.0. This fixture is independent of the main Sandstorm build.

For manual use, create a private directory and run the fixture in one terminal:

```sh
make -C rust-shell cpp-fixture
fixture_dir=$(mktemp -d /tmp/rust-shell-fixture.XXXXXX)
printf 'Fixture socket: %s/fixture.sock\n' "$fixture_dir"
rust-shell/target/cpp-fixture "$fixture_dir/fixture.sock"
```

In another terminal, pass the printed socket path to Rust:

```sh
RUST_SHELL_FIXTURE_SOCKET=/tmp/rust-shell-fixture.XXXXXX/fixture.sock make -C rust-shell run
```

The socket path is operator configuration, never browser input. An unset/empty
variable disables `interop()`. It only exposes the dedicated `fixture.capnp` API;
do not point it at Sandstorm's real backend. The notification UI remains the same;
the browser test probes exercise the C++ API. Stop both processes to end a manual
run, then remove your temporary directory. Existing socket paths are not overwritten.

Rust lazily opens one Unix connection per browser connection, with a two-second
connect timeout. The WebSocket task explicitly cancels its Unix RPC task when
closing, including while forwarded capabilities or callbacks are still alive.
Dropping a reference alone was insufficient in the disconnect test; the scope
guard is required to release C++ resources. A backend failure leaves existing
capabilities broken; it does not silently rebind them or replay mutations. A
fresh browser connection can connect after the fixture restarts. Rust notification
operations continue to work when C++ is unavailable.

The C++ service limits live counters to 64 and live stream capabilities to 16
across its clients. Streams send up to 64 chunks of at most 16 KiB, with exactly
one unacknowledged `ByteSink.write()` at a time. Slow receivers cannot cause a
growing stream queue. Cancellation/release stops the task; disconnect releases
all capabilities for that browser. Statistics are fixture-only diagnostics.

## Dependency baseline

Branch `rust-ui` is based on `sandcats-org` (`ce66be7ef`), which includes
the Sandhost DNS/certificate backend and starts from `0296814d0` on `meteor-3.5`. The proposal's inspected
`capnp-es` branch is `555d51a53`; its much broader shell/isolate changes have not
been merged. That branch used a vendored shell archive from fork commit
`6b427072da39beef24c8d391ba69d012706610af` and a separate `@mnutt` isolate runtime.

Per the spike's explicit dependency choice, this frontend uses exactly
**`@mnutt/capnp-es@0.8.0`**, installed through the npm alias
`"capnp-es": "npm:@mnutt/capnp-es@0.8.0"`. The alias matches the import emitted by
that compiler. Compiler and runtime therefore come from the same fork/version;
the public unscoped package and local personal checkouts are not dependencies.
The lockfile records the scoped tarball URL and integrity. Generated bindings
are built from `schema/shell.capnp` and `schema/fixture.capnp`, not checked in.
The fixture schema is compiled by Rust, TypeScript, and C++ toolchains.
The frontend uses `capnpc-ts --browser` so the bundler can remove unused bindings.
Clients and servers register their interfaces on construction. The five admin
services use `--lazy-interface`. Each admin screen imports its interface from
the generated shell module and passes it to `getService()` so the client stays
out of the initial bundle while RPC calls can still be pipelined.

The main shell and standalone viewer use the same generated files. `npm run build` builds
the viewer in a separate Vite pass so it only bundles the RPC bindings it uses.
Both passes write to `frontend/dist` and emit Brotli and gzip copies of the
JavaScript, CSS, and SVG assets alongside the original files. The production server chooses
an encoding using `Accept-Encoding`. Fingerprinted JS, CSS, and SVG files under
`/_sandstorm/viewer/assets/` are immutable for one year. Keep the content hash
in these filenames so updated pages always reference the new assets.

The generator specializes branded generic results. For example, `Result(InstallationState)`
exposes an `InstallationState` value, verified by `frontend/tests/schema-types.ts`.

The native frontend uses typed `Installer`/`Installation`, `Account`, `Sharing`,
`NotificationHandle`, and `PowerboxRequest` capabilities. Grain and notification views own independent
query subscriptions. The experimental Rust API has no backward-compatibility
contract: superseded methods are removed, ordinals can change, and frontend/server
bindings must be deployed together. The private Meteor adapter still uses JSON
internally. Sharing roles, grants and edits cross the browser boundary as typed
structures; label-only edits explicitly preserve existing custom permissions.
Expected installation, account, sharing, notification, grain, app-list, shared-view,
and Powerbox denials use `Result.failure`, with
a typed code and a readable message. Unexpected transport/backend errors remain
RPC failures; these views display a generic outcome-uncertain message instead of
protocol details and never automatically retry a mutation. Grain and notification
query observers deliver `Result(Page)` and terminate after a policy failure;
the client preserves that reason when the terminal signal follows. Expired
resource operations have an explicit `expired` failure code; Meteor storage-quota
denials use `quotaExceeded` without introducing a new quota.

Installation factories remain pipelinable: `Installer.open` returns a selector
capability, while its typed operations validate package IDs and recheck policy.
App lists preserve the page returned by Meteor without a second Rust truncation.
Template role IDs match Meteor's signed 32-bit `Match.Integer` contract.

Installation catalog/status results include advisory `InstallPermissions`.
The UI explains invitation, demo, and free-account upload restrictions before
offering the corresponding action. These flags confer no authority: download URL
restrictions, package checks, and account authorization still run on every write.

Rust dependencies use `Cargo.lock`; Cap'n Proto is pinned to the 0.25 family.
The full baseline Meteor suite has **not** been run, so this is not completion
of the proposal's Phase 0 or Phase 1 exit gate.

## Completed browser RPC audit

The `shell.capnp` audit backlog is complete for the implemented Rust-shell
features. This is separate from completing the architecture proposal or porting
all remaining main-shell features.

| Area | Final contract |
| --- | --- |
| Wire payloads | Domain structs, enums, unions, and branded `Result(T)`; no JSON-text browser RPCs or superseded compatibility methods. Display reports, URLs, webkeys, and encoded app Powerbox descriptors remain text by design. |
| Capability authority | Account, installation, notification, sharing, grain, and Powerbox handles scope operations; IDs are selectors and Meteor rechecks authority. Public shared-view bootstrap cannot expose account Shell authority. |
| Application failures | Expected denials, validation errors, and expiry are typed values, including shared-link inspection/opening and app lists. Query observers deliver typed terminal failures. Transport/backend faults remain exceptions with safe UI messages. |
| Factories and pipelining | Pure capability factories remain immediately callable; installation input validation occurs in typed operations. Grain opens return metadata and their lease together on success only. |
| Observation | Per-view query subscriptions, acknowledged serialized callbacks, explicit cancellation/release, and terminal signals. Typed failure reasons survive subsequent closure; late callbacks after disposal are ignored. |
| Lifetimes | Late opens release capabilities; malformed grain projections/URLs clean up sessions. Client cancellation deadlines release handles even if the acknowledgment never arrives. Closed Powerbox state terminates instead of polling indefinitely. |
| Mutations | Follow-up read or authorization failures after a completed write are uncertain outcomes, never apparent policy rejections. No automatic replay. Definite policy rejections remain distinct from unknown outcomes; account/generation guards protect state during navigation and account changes. |
| Limits | No additional production RPC throughput, connection, question, capability, subscription, grain, or share quotas. Transport framing follows the existing Meteor default; canonical validation and page sizing remain with Meteor. |
| Bindings | Compiler/runtime pinned together at `@mnutt/capnp-es` 0.8.0; schema-type tests check branded payloads, including capability-bearing opens and observer arguments. Frontend and server deploy together. |

Intentional RPC exceptions remain for malformed protocol data, failed capability
factories on the wrong bootstrap (such as real-account operations in fixture
mode), entropy/internal projection failures, transport loss, observer delivery
failure, and best-effort close/cancel failures. These are not successful domain
results or reasons to retry a mutation. Connection recovery and root-summary
subscription failure trigger reauthentication/revalidation rather than retaining
stale account projections. Fixture-only methods and the C++ interoperability
fixture remain explicitly gated test surfaces.

Validation covers Rust unit/lifetime tests; frontend state and browser RPC tests;
public/shared versus account authority; typed failure and callback delivery;
post-write revocation across account and grain operations;
real packaged grain creation, permission revocation, sharing, templates, and
Powerbox; and packaged account/profile/list flows. The full baseline Meteor suite
is still a separate migration exit gate. The private Meteor adapter deliberately
continues using JSON over its Unix socket; direct Mongo access and provider
feature parity are not part of this audit.

Final verification for this audit: `make -C rust-shell test` passed 17 Rust tests
and 72 frontend/browser tests, along with formatting, Clippy, Svelte and TypeScript
checks. `make fast` produced the update bundle. `make -C rust-shell test-package`
passed 100 assertions, and the packaged authentication suite passed 18 account/profile/list assertions.

## Grain management

Owners can open **Scheduled tasks** from the grain toolbar. Administrators can see
the same task fields across grains under **Administration → Scheduled tasks**.
Both lists refresh every three seconds while open. The server checks access on
every page read and keeps scheduler callbacks private.

Use **Grains → Transfer grains** to copy grains to another Sandstorm server.
Enter its HTTPS origin, authorize access, and follow the link to choose grains
on the destination. Only authorize a trusted server. The invitation permits it
to download all active grains you owned at authorization time, including those
you leave unchecked. Install the corresponding apps on the destination first.
The source keeps the originals. Sharing links and permissions do not move.

One transfer per account can run at a time. The server processes grains one at a
time and keeps working if you close the tab. Return to `/transfers` to pause,
retry failed copies or cancel. A restore already submitted can finish during a
pause. MongoDB records each copied grain and its progress together. Queues
expire after two hours. The destination stores the source grant until revocation
or expiry. After a restart, reopen this page on the source in the original
signed-in browser and resume on the destination. Completed grains remain.
The destination requests revocation on completion or cancellation. If the
source is unreachable, retry revocation or revoke access directly on the
source. The source lists up to 10,000 grains per transfer.

Owners can use **Clone grain** to open an independent copy named “Copy of …”.
The server creates and restores an archive using the usual ownership and quota
checks. The temporary archive stays on the server and is queued for cleanup.

Owners can prepare and download ZIP backups from the **Download backup**
panel in the grain toolbar. Reopening the panel during preparation reuses the
pending request. Once it finishes, reopening prepares a fresh archive.
`GrainHandle.prepareBackup()` snapshots canonical `GrainInfo` metadata in Mongo
and calls the private C++ backend directly. It preserves owner identity, historical
users, current recipients' login credentials/profiles, and localized display names.
Collections retain the warning about missing linked grains. Rust rechecks account
and grain ownership before making the completed archive available.

Private `rustShellBackups` records track preparation, readiness, consumption, and
cleanup. They are account-bound and never registered as legacy bearer file tokens.
The HTTP handler opens the completed archive, atomically consumes its token under
the shared authorization transaction, then unlinks it and streams the open file
with backpressure. HEAD requests do not consume tokens. Concurrent downloads have
only one winner; legacy download/upload/restore cannot use native tokens.

Unused and interrupted backups retain the existing two-hour cleanup window.
Consumed, failed, and expired rows remain until archive cleanup succeeds. The
native file cleanup worker observes Mongo changes and schedules the next expiry,
so cleanup works without Meteor and survives Rust restarts. Backend deletion waits
for an in-progress backup to finish before unlinking, preventing a late writer
from recreating the archive. Failed backup creation also clears the backend's
temporary grain state.

The bundle sets `RUST_SHELL_BACKUP_DIR=/var/sandstorm/backups`, the local archive
directory accessible under the service UID. Creation, metadata, authorization,
streaming, and cleanup no longer use the Meteor bridge. Legacy backup/restore
methods remain for the main shell; the former Rust-specific bridge helpers are
removed. Retired native file tokens are still rejected by legacy bearer endpoints.

The Grains page offers **Restore backup**. `Shell.beginBackupRestore()` mints a
one-use, account-bound HTTP upload URL and a scoped `BackupRestore` capability.
Uploads stream directly to disk with backpressure; there is no additional archive
size limit. `BackupRestore.restore()` calls the private backend, checks the
installed (or development) app version, preserves identity and old-user metadata,
and publishes a new grain in a guarded Mongo transaction. It never overwrites an
existing grain. The UI opens the new grain after successful publication.

The `rustShellBackups` record tracks upload, extraction, and publication. Failed
or abandoned attempts expire under the existing two-hour policy. A failed restore
retains its target grain ID until cleanup succeeds; successful publication clears
that cleanup target atomically with inserting the grain. Per-file locks prevent
local cleanup from overtaking a claimed operation, without blocking unrelated
uploads. Cleanup skips busy jobs and retries. Browser disconnection does not
cancel a claimed restore or cause it to replay.

Invitation and quota eligibility are native Mongo checks at preparation,
extraction claim, and final publication. They preserve account/demo eligibility,
organization login credentials (email domains, hosted Google domains, LDAP,
OIDC, and SAML), administrator quota exemption, plan experiments, referral and
plan bonuses, and the existing demo limits. Only owned, non-trashed grains count
against the grain quota. The publication transaction rechecks current usage and
serializes against account changes and other native restores.

Rust refreshes LDAP storage quotas directly and checks the cached value in the restore transaction. No LDAP call is made when quotas are disabled, for administrators,
or without a configured quota attribute. The old `checkBackupRestore` bridge
operation is removed.

`RUST_SHELL_ALLOW_UNINVITED` matches Meteor's `public.allowUninvited` in standalone
development; bundled installs explicitly set it false, matching their generated
Meteor settings. The existing referrals flag also implies quota enforcement,
matching `public.quotaEnabled`. Mongo `quotaEnabled` covers non-billing installs.
The supervisor reports allocated disk bytes through its grain-bound core. Rust
records the grain size and applies its change to the owner's storage usage in
one transaction when quotas are enabled. The first measurement for an older
grain without a recorded size establishes its baseline.

App session activity uses the same delivery transaction as background events. Rust rechecks the session permissions before publication. Identified actors retain their read state and may be subscribed to the grain or thread by the event type. Anonymous sessions produce separately grouped notifications without an account identity.

Background activity is also grain-bound. Rust resolves mentioned identity
capabilities and reads the event definition from the grain’s cached ViewInfo.
Subscriptions and mutes select recipients, and current grain permissions bound
who can see restricted events. Each delivery updates a grouped bell notice and
enqueues a short-lived desktop notification in the same Mongo transaction.
Background events have no acting account.

The shared backend validates backup/restore path IDs, removes partial grain directories on extraction
failure, and waits for the extractor to exit successfully before returning
metadata. Extraction stays tracked after caller disconnection; grain deletion
waits for it to finish. Rollback only owns a newly created directory, so a failed
restore cannot remove an existing grain. The `backend-restore` recovery
case creates a grain through the Rust UI with Meteor disabled. A separate test
C++ Cap’n Proto client uses the backend socket to check invalid IDs,
malformed archives, existing-directory preservation, successful extraction,
and deletion during restore.

Owned grains have a native **Restart app** toolbar control that acts immediately,
matching the legacy shell.
`GrainHandle.restart()` uses the same owner check and session-preserving shutdown
as the legacy `shutdownGrain` method. Rust checks login authority immediately
before shutdown and confirms it afterward. Only a confirmed success reloads the
caller's iframe, preserving its current path, query, fragment, and session. Failed
or uncertain operations are displayed beside the app and are never replayed.
The `GrainView.owned` field is an advisory UI hint, not authorization.

The Grains and Trash pages support page-local selection, bulk trash/restore, and
confirmed permanent deletion. Deleting an owned grain removes its data; deleting
a shared grain only forgets that account's saved access. Batches stop on the first
failure, report confirmed successes, and never automatically retry mutations.

`Shell.grain()` returns an account-scoped `GrainHandle` without opening an app.
Its typed state read and restore operations use native Mongo. State lookup prefers
an owned grain, otherwise the current recipient's saved UI-view tokens, preserving
the existing active/trashed/unavailable semantics. This is list state, not permission
to open the grain. Restoration atomically clears `trashed` on the owned grain and
all of the current account's saved tokens. It leaves other recipients, foreign
owner data, titles, revocation, and suspension unchanged. The shared transaction
guard protects against concurrent logout or source-token revocation. Missing or
foreign unsaved grains cannot be restored; repeated restoration is a no-op.

Trash also uses native Mongo: one guarded transaction marks the owned grain and
all of the current recipient's saved tokens, preserving existing trash timestamps.
Owner trash removes every session for that grain; recipient trash removes only that
account's Rust-shell sessions. Other recipients' tokens and sessions, legacy
recipient sessions, revocation flags, and owner data remain unchanged. After commit,
Rust shuts down an owned grain through the private backend socket. A failed shutdown
leaves the committed trash state intact and reports an uncertain result without
replaying the mutation. Shared-grain trash needs no backend connection.

Permanent removal also uses native Mongo and the private backend. An authorized
transaction removes owned grain metadata, sessions, activity subscriptions, scheduled
jobs and callback tokens, legacy/webkey tokens, capabilities held by that grain,
and the owner's trashed self-shares. API hosts are removed with their tokens. Other
recipients' saved shares remain, matching legacy behavior. The transaction records
delete statistics, adjusts owner storage usage, and marks app packages for the
existing package garbage collector.

The same transaction inserts a durable `rustShellPendingGrainDeletes` record. Rust
attempts backend file deletion immediately and removes that record only after an
acknowledgment. A cleanup worker observes the shared Mongo change stream and resumes
pending work after restart, backing off five seconds after failures. Only this
idempotent filesystem cleanup is retried; user mutations and accounting are not
replayed. Failed cleanup is reported as an unconfirmed result while the grain stays
logically deleted. Pending jobs are internal authority and survive logout.

Forgetting a shared grain removes only the current recipient's trashed saved tokens
and their API hosts, preserving distinct valid identity IDs, current profile, and
credential IDs in the owner's `oldUsers` history. Owner data and other recipients'
shares remain intact. Both deletion paths require the item to be in Trash.

The production bridge state/restore/trash/remove branches are removed; the legacy
shell retains its own methods. Grain-list subscriptions include
Trash, and both shells' trash operations close affected native sessions. Closed workspaces query authoritative management state
before removing saved reload entries; absence from a paginated list is not proof
that a grain was deleted. In-process RPC tests track owner and recipient states
through sharing, trash, restore and removal. The installed recovery test exercises
bulk restoration and trash with Meteor suspended, including live list
updates, recipient session isolation, and shutdown of a running owned grain. It
also tests permanent removal/forgetting and recovers a real grain's pending file
deletion after a deliberately unavailable backend socket and Rust restart.

### Native grain restart and backend connection

Installed Rust shells connect directly to the existing C++ Backend capability over
`/var/sandstorm/socket/rust-shell-backend`. The backend owns this Unix socket,
created with mode 0600 under the service account; it is never a browser endpoint.
The supervisor supplies its path through `RUST_SHELL_BACKEND_SOCKET`.

Restart validates the login and grain ownership in Mongo, connects, rechecks
ownership, and invokes `Backend.shutdownGrain`. This stops the supervisor without
removing gateway sessions or grain data. Already stopped grains succeed. Unlike
`getGrain`, this command does not refresh a core through Meteor. Backend deletion
shares the same stop implementation. Rust never retries an issued restart, and
loss of the backend connection produces an uncertain-outcome error, not success.
The production bridge's restart branch is removed; the legacy shell keeps its own
restart method. Opening grains and other execution operations still use their
existing owners.

The `sandstorm-schema` crate builds the Rust bindings for the shell, fixture, and
canonical backend schemas. Cargo reuses these bindings when only the server
changes. The crate includes a guarded code-generator
workaround for two annotation/type naming collisions in capnpc 0.25. Tests cover
owner-only authorization, revoked sessions, backend disconnects without replay,
and a real grain shutdown with Meteor suspended while preserving its sessions.

## Browser-tab workspace restoration

Open grain IDs and app paths are saved in `sessionStorage`, separately for each
account and browser tab. Reloading restores background grains as well as the
current route, including when the current page is Apps or Notifications. Shared
links are saved as their URLs in the same tab-scoped storage; anonymous shared
workspaces use a separate scope. Closing a grain removes it from the saved list.
Login and authorization-completion pages do not start background grains.

Restoration creates fresh, authorized sessions; session IDs, RPC capabilities,
rendered templates, and iframe contents are not persisted. Deleted or denied
grains are dropped after a failed restore. A transport reconnect still does not
replay grain opens or other operations; a full page reload is the user's request
to restore the saved workspace. Storage being unavailable does not prevent use.

## Installed restart and update recovery

After `make -C rust-shell package-standalone`, run `make -C rust-shell test-recovery`. This dedicated gate
uses `tests/run-local.sh` to install the bundle in a fresh `tests/tmp-sandstorm.XXXXXXXX` directory, creates
a test account and grain, and enables the packaged HTTPS gateway and Rust shell
with a short-lived test certificate. It refuses any other installation directory
and runs separately from the ordinary packaged Playwright tests.

A browser stays open through both `sandstorm restart` and `sandstorm update`.
The gate checks that the login cookie, iframe and application state survive.
A title change written to MongoDB must reach the open grain and the grain list.
Reloading must reopen the grain without signing in again. The separate
`maintenance` case restarts the gateway with no cached keys, restarts Rust,
rotates the certificate on both HTTPS listeners, removes it, and restores it.
Admin certificate uploads are validated before persistence even without a Meteor
gateway callback, using the configured private-key password when present.

The installed recovery gate passed against the fast bundle. This is a same-bundle
update smoke test, not a cross-version database migration test or a live-server
certificate renewal test. It does not modify the development installation.

## Executor and transport

A current-thread Tokio runtime runs a `LocalSet`. Axum transfers upgraded sockets
through a bounded channel into local RPC tasks. Non-`Send` capability state never
crosses onto a worker thread. A bounded 64 KiB duplex stream adapts WebSocket
messages to `capnp-rpc`'s two-party byte-stream transport.

Wire format: one **unpacked** Cap'n Proto message, including its segment table,
per binary WebSocket message. Multiple Cap'n Proto segments are supported.
Malformed/truncated frames, trailing bytes, text messages, and oversized messages
close the connection. Inbound messages allow `0x3ffffff` bytes (about 64 MiB),
matching the bundled Meteor default SockJS transport: `ddp-server` supplies no
`maxLength` override to faye, whose websocket-driver uses that `MAX_LENGTH`.
This describes the default transport, not Meteor's optional UWS backend or a
custom deployment override. Cap'n Proto uses its standard reader validation.

The Rust shell adds no rate, connection, in-flight call, capability-reference,
subscription, grain, sharing-link, or pending-sign-in quotas. Browser send/receive
queues have no extra application-level ceiling. Internal bridge responses are
not capped separately. Pagination controls the size of individual list pages,
not the total available records. Existing Meteor account policy and native DDP
login rate limiting remain authoritative. Profile image size restrictions come
from the existing Meteor upload handler.

Unsolicited and duplicate returns are still rejected before the pinned
capnp-rpc 0.25.1 runtime indexes its question table. This validates the protocol;
it does not limit how many questions may be outstanding. A canceled question
can receive its one late reply. Mutations are never automatically replayed.

Lifecycle deadlines remain: observer delivery has one call in flight and a
ten-second deadline; failed delivery ends that observation. Linked-session
expiry, account revocation, and transport failure still require revalidation.
Per-resource write guards prevent conflicting simultaneous mutations, while
unrelated accounts and sessions can operate concurrently. Host/Origin checks,
scoped capabilities and idempotent cleanup remain enforced.

### Rust server security review (2026-11-18)

Reviewed all handwritten Rust server modules, the generated-schema entry points,
private bridge boundary, session/lease cancellation, and supervisor launch/TLS
configuration. No account-authentication or shared-webkey permission bypass was
found in this review. The Rust process runs as the Sandstorm service user behind
the existing TLS gateway, with a mode-0600 Unix listener, operation deadlines, no general URL fetch interface, and no handwritten unsafe blocks.
That service UID is a broad trust boundary, not a separate privilege sandbox.

The review originally added resource quotas; these were subsequently removed
to avoid stricter limits than Meteor. Retained fixes address repeated close
amplification and an unchecked question-ID indexing path in capnp-rpc 0.25.1
(rejected at our transport boundary). The latter could panic a connection task,
not a confirmed whole-process crash or memory-corruption exploit. Added tests for
unauthenticated malformed replies/floods, aligned envelope parsing, cookie
ambiguity, and admission under actual concurrent Unix-socket requests. Existing
session/revocation and C++ capability-forwarding tests remain required.

The locked dependency audit scanned 137 crates against 1,533 RustSec advisories.
Updated transitive rand 0.9.2 to 0.9.3 for RUSTSEC-2026-0097 (custom-logger
reentrancy; that trigger is not configured here). The updated lockfile reports
no vulnerabilities or informational warnings in that database snapshot.

This is not a formal security certification or a full gateway/Meteor audit.
Per-source abuse controls at the gateway, sustained adversarial load testing,
protocol fuzzing, and explicit OS memory/CPU isolation remain outstanding. A
public visitor can consume resources through the shared-view endpoint. Origin
checking is not account authentication. There are no extra Rust-shell admission
quotas or claims of a formal upper bound on RPC allocations.

## Validation

From the repository root:

| Command | Use it for |
| --- | --- |
| `make test-rust-shell` | Standalone CI suite. Builds the Rust-only package and test app, runs Rust and frontend checks, then tests fresh installation and recovery. |
| `make -C rust-shell test-interop` | Builds both shells and runs the cross-runtime Mongo mail test, installed Meteor browser checks, mode switching and recovery with both shells. |
| `make -C rust-shell test` | Day-to-day checks. Builds the shell and RPC fixture, checks formatting and types, runs Clippy, and runs the default Rust and frontend tests. |

The full command also works under its original name, `make -C rust-shell test-all`.
The standalone build lives in `build/rust`. It needs Node for Vite and Playwright.
It requires no Meteor toolchain or npm install in `shell/`. The packaged server
contains neither the Meteor shell nor its Node runtime. Install this tarball with
`install.sh -r HTTPS_PORT` or update an installation already running with
`RUST_SHELL_ONLY=yes`. The dual build stays in `build/dev`.

Rust tests in the full suite and `test-mongo` use up to two threads by default.
Set `RUST_TEST_THREADS=1` for a low-memory machine or a serial run.
The installed suites bind fixed ports, so run one suite at a time. Each recovery
scenario gets a private copy of an unstarted installation with separate
configuration and data directories.

See the [Nightwatch coverage table](nightwatch-coverage.md) for native coverage,
dual-shell regressions and outstanding gaps. Use repository tests for business
logic and persistence. For public methods, permissions, subscriptions and typed
failures, use [test_rpc](server/src/repository/test_rpc.rs). Its `run` helper
owns a disposable MongoDB replica set and a Tokio local task set. Use `login`
to obtain a test account ID and a real in-process `shell::Client` for each user.
These tests run with `make -C rust-shell test-mongo`. For a focused example, run
`cargo test --manifest-path rust-shell/Cargo.toml notification_account_scope -- --ignored`.
Use Playwright for rendering, navigation and user actions. Keep installed tests
for behavior that depends on the transport, gateway or background workers.

Run the installed compatibility tests with `make -C rust-shell test-package`.
Playwright shares one disposable server across auth, server regressions, Mongo observation, and real
grain workflows, with a fresh browser context for each. To select one workflow,
set `PACKAGE_TEST=auth`, `server`, `observation`, or `grain`. To rerun a single installed
recovery case after building the package, use
`make -C rust-shell test-recovery RUST_RECOVERY_CASE=cold-activity`.
The `account-profile` and `app-hooks` cases use a grain written in Meteor.
They run under `test-interop`. To include them on the standalone server, set
`SANDSTORM_METEOR_TESTAPP_PATH` to the absolute path of a prebuilt
`meteor-testapp.spk`. All other registered cases run without it.
The `roundcube` case downloads the pinned Roundcube test package from dl.sandstorm.org.
It runs the mailbox with Meteor disabled and uses loopback SMTP for both delivery directions.
List the available cases with `node rust-shell/frontend/tests/recovery-cases.cjs`.
The repository-wide native CTest suite is separate.

Browser tests launch the compiled server on a temporary loopback port and use
`/usr/bin/chromium`; set `CHROMIUM=/path/to/chromium` for another installation.
They require permission to bind local sockets and launch Chromium.
The HTTPS test also requires `openssl`; it creates a short-lived local certificate
in its private test directory. It verifies the certificate with an explicit CA,
then tests HTTPS/WSS and origin rejection through a Unix-socket proxy. It does not
contact an ACME server or install a test CA in the system trust store.

Coverage includes UI add/dismiss/empty/reconnect flows, tab isolation, observer
callbacks, pipelined calls on returned capabilities, cancel/release/re-subscribe,
exceptions, foreign-origin rejection, malformed/oversized input and mobile width.
Rust tests cover framing boundaries, segmented frames and size limits.

Authentication tests use the production bridge core and HTTP handler with an
in-memory database adapter: one-use grants, account isolation, shared writes,
account switching across tabs, logout, expiration, and source-token revocation.
The installed Playwright auth case exercises OAuth, credential linking, profiles,
grain queries and email-code handling against real Meteor methods and Mongo.
Its OAuth credentials are synthetic. The installed grain case exercises nested
Powerbox provider-session isolation. The browser suite mocks all four provider popups and
checks native pagination and account controls.

The actual Meteor notification regression (`tests/tests/notifications.js`) also
passed against the fast bundle in an isolated Sandstorm server, covering the
shared mutation functions and publication scoping. Native Sandstorm CTests pass.
The full `make test` target currently stops at an audit finding in the separate
Meteor test-app packaging step; the notification regression was run directly via
`tests/run-local.sh` because it does not need that app. The user confirmed the
deployed HTTPS handoff and shared notification behavior on yertle.sandhost.org.
Observation tests cover idle reads, burst coalescing, snapshot/read races, gaps
between requests, revocation, operation beyond former quotas, heartbeat deadlines, and cleanup.
The installed Playwright observation case exercises the actual Meteor/Mongo adapter in an
isolated server, including legacy inserts, owned/shared grain renames, sender renames, read/dismiss,
recipient isolation, token revocation, and source-login revocation. Browser tests
also check that sender names render as text rather than HTML. Grain-menu checks
cover recipient isolation, shared/owned deduplication, trash/restore, limits, and
revocation; browser checks cover title/app filtering, ownership filtering, sorting, links,
reload persistence, account switching, and clearing the list on logout.

The C++ suite additionally checks pipelining across both connections, an observer
that calls back into C++ while C++ awaits its response, explicit counter release,
64 KiB of verified ordered stream data, a deliberately blocked reader, stream
cancellation, and zero live counters/streams after disconnect. It kills and
restarts the C++ fixture to verify old-capability failure and fresh-connection
recovery. Each test owns its child processes and socket directory; cleanup has a
deadline and removes only those artifacts.

The frontend dependency installation reported zero npm audit findings during this
change's validation. This is separate from the main Meteor dependency tree.

## Frontend organization and operation policy

`App.svelte` composes route pages and layout. `Notifications.svelte`, `Grains.svelte`,
`Apps.svelte`, and `GrainFrame.svelte` own their presentation and local form state.
`workspace.ts` owns the mounted tabs and their independent `GrainService` instances;
app callbacks address their own grain ID, never the currently selected tab.
Reload restores the browser tab's saved workspace, as described above.
`styles.css` holds semantic `--ss-*` tokens and a minimal document reset.
Shared controls live in `components/ui`; their styles are scoped to the component.
Bits UI supplies button and dialog behavior, while simple input/select controls
retain native semantics. See `frontend/src/components/ui/README.md` for the
component contract and visual direction. Navigation links support
normal browser modifiers/new tabs; client navigation updates the document title,
focuses the route content, and announces the page name.

`lib/shell.ts` composes the services into plain `ShellState`. `connection.ts` alone
owns authentication, the transport, subscriptions, and reconnect policy.
`grains.ts` owns the active capability and template lifetime; `apps.ts` owns
account-scoped creation outcomes. `navigation.ts` owns route intent, separately
from connection recovery. `protocol.ts` validates untrusted message payloads;
frame/popup owners still enforce exact origin, source window, and popup nonce.
`sharing.ts` defines sharing DTOs and validates app-requested link paths;
`SharingDialog.svelte` owns the sharing panel state and temporary bearer URLs.

Ordinary RPCs have a ten-second browser deadline and are aborted locally when
the connection changes. An ordinary operation timeout leaves the connection and
other capabilities intact; it never replays the operation. Transport or summary
subscription failure still reconnects the shell. Navigation detaches the frame immediately; remote cleanup is bounded,
and late open results are released. Connection errors are separate from
notification/grain operation errors so snapshots cannot erase an unknown-outcome
warning. A timeout does not prove a mutation failed on the server.

`npm run check` checks Svelte/TypeScript and the trusted public offer-template
script. Focused tests cover deadlines, late cleanup, account-scoped creation,
mutation-error retention, navigation, malformed structured clones, title
subscriptions, and popup blocking in addition to the browser integration suite.

## Ownership ledger and next steps

| Feature | Authority / storage | Owner | Validation / rollback |
| --- | --- | --- | --- |
| Fixture notifications | Connection-local memory; no account authority | Rust fixture service | Browser/Rust tests; stop Rust |
| C++ fixture capabilities | In-memory counters/streams; optional local socket | Separate C++ fixture; Rust owns connections | Three-language integration tests; unset fixture socket |
| Real notifications | Account-scoped Mongo records | Rust reads, details, read markers and ordinary/update dismissal; ongoing capabilities retain their existing owner | Mongo and installed recovery with Meteor stopped |
| Account settings | Account and linked credentials in Mongo | Rust account reads, primary email and credential linking/permissions and native SAML assertion verification | Provider verification unit tests, Mongo authorization tests, in-process account RPC and installed email delivery |
| Packages | Verified C++ packages and Mongo metadata | Rust installer, maintenance and collector; C++ verification/unpacking | Native install, maintenance and restart recovery tests |
| Sharing and Powerbox | Existing permission and capability authority | Existing shell/backend | Dedicated bridge/browser tests; full legacy baseline remains separate |
| HTTPS and certificate renewal | Native private TLS key source; existing issuance/renewal | Shared gateway TLS context; Mongo change stream | Installed gateway restart, rotation, removal/restoration with Meteor suspended |
| Rust process lifecycle | Optional config, packaged executable and private Unix socket | Existing Sandstorm monitor | Config tests; remove secondary-port config to disable |
| Grain menu | Account-owned grains and recipient token metadata | Meteor projection; Rust/Svelte display | Mongo/browser tests; disable secondary listener |
| Grain UI sessions | Meteor account and permission checks; existing session records | Meteor creates/revokes; Rust owns lease lifetime; gateway serves frames | Real test-app and Rust/browser lifecycle tests |
| Grain execution | Existing backend/supervisors | Rust authorizes restart/trash/deletion and calls the private backend socket; opening retains its existing owner | Packaged restart, trash, deletion and interrupted cleanup recovery with Meteor suspended |

Next useful slices:

1. Add notification app icons and localized copy.
2. Validate main-shell visual/behavioral parity before migrating production UI.
   Installed restart/update recovery now has the dedicated gate described above.
3. Extend embedded-app compatibility (Powerbox and other postMessage APIs), with
   existing services retaining authority and lifecycle ownership.

This preview establishes the executable stack and bounded three-language
interoperability evidence. It does not establish generic membrane behavior,
production Backend compatibility or production feature parity.

### Native app installation and updates

Confirming an already verified (`ready`) package publishes the account's launch
actions in one authorized Mongo transaction. Invitation and downgrade checks run
in that transaction; only actions with `input.none` are installed, with the original
commands and localized metadata. Other accounts and existing grains are untouched.
Old package versions are queued for the existing installer's cleanup. Publication
increments a package revision; the cleanup worker compares it before claiming
deletion, preventing a stale no-references check from deleting the newly installed
package. Insert failure rolls the action replacement and package protection back
together. A status-read failure after commit reports an uncertain result and never
replays confirmation. The installed recovery gate confirms a ready package with
Meteor paused and verifies its published actions.

Grain upgrades also run natively. An authorized transaction checks the installed
version, protects the target package against cleanup, updates only eligible owned
grains (including same-version package replacements), rotates their session salt,
and removes their sessions. The application then waits for the C++ backend to stop
all affected runtimes. Browser disconnects do not cancel this work. Backend failure
reports that versions changed but some grains need a restart; shutdowns are never
automatically replayed. A process crash after commit can likewise require a manual
restart of an old runtime. Newer grains and other accounts are untouched.
The recovery gate upgrades a running test grain with Meteor paused and checks
that its supervisor exits; Mongo tests cover selection and transaction rollback.

Catalog, install/upload eligibility, available updates, and package status are read
natively from Mongo. Installation observers use the shared change stream, with a
separate dependency channel for packages, user actions, grains, account/credential
records, and settings. Idle watches recheck login expiry and revocation without
polling package status. Stream gaps require fresh authorized projections. Upgrade
counts and installed versions are scoped to the caller's account. Package downloads,
verification, and uploads now use native Rust orchestration and the C++ verifier.
The installed recovery gate reads catalog/status and observes package progress with
Meteor paused; Mongo tests cover invitation/demo/organization eligibility, account
isolation, configured URL validation, and live revocation.

On **Apps**, **Install from App Market** opens the configured market directly.
Choose **Upload an SPK** to select a local package, or **Available updates** to
review updates from the server's app index. Market links use the Rust origin as
their return host. `/install/:packageId?url=...` survives reload and sign-in.
Download is explicit, and installing the verified package requires confirmation.
Installing updates the account's app actions; **Upgrade existing grains** is a
separate action that restarts only that account's eligible grains. Newer grain
versions are never downgraded, and the native UI rejects downgrading installed
app actions.

The scoped `Installation` operations revalidate the linked account. Downloads are
durable jobs in `packages`, identified by a generation; Meteor excludes native
jobs from its installer observer. Rust resumes jobs on startup, first checking
whether C++ already saved the verified package. HTTP redirects resolve and pin
each destination against the existing special-address and administrator blacklist
rules. Explicit HTTP(S) proxies retain responsibility for destination policy, as
in the legacy downloader. Bytes stream to the C++ `PackageUploadStream`; Rust
checks SHA-256 against the requested package ID before `saveAs`. Signature
verification and unpacking remain in C++. Manifest, static assets, and ready
status publish atomically, guarded by the job generation. Removed or superseded
jobs cancel their streams. Failed jobs require an explicit retry.

SPK uploads use authenticated same-origin `POST /upload-package`, with an exact
Origin check and upload eligibility checked before receiving bytes and again
before requesting publication. There is no cross-origin upload credential or
Meteor endpoint. An interrupted upload must be explicitly retried. Background
app-index refresh, update notifications, Keybase enrichment, and unused-package cleanup run in
Rust whenever the Rust shell is enabled. Legacy UI requests enqueue work in the
shared database; Meteor's background timers and package collector defer to Rust.
The installation page owns an `Installation` capability and status subscription.
The installed recovery gate uploads and publishes a real SPK
with Meteor paused, rejects anonymous/cross-origin uploads and hash mismatches,
checks redirect address policy, and resumes a download after killing Rust.

Maintenance schedules live in `rustShellMaintenance`. Index refresh uses the
existing daily cadence, also refreshing when its configured source changes or an
administrator requests it. Downloads are requested only for installed or
preinstalled apps with newer index versions. Their verified app ID and version
must match the index. Disabling updates or changing sources during a fetch prevents
stale publication. Failed metadata requests retain their work and retry later;
they cannot block unrelated downloads or cleanup.

Update notifications are published in a transaction with package retention and
completion markers. Multiple launch actions do not create duplicate notices, and
restarts/refreshes do not make the same update unread again. Dismissal queues
package cleanup natively. The collector checks app actions, grains, notifications,
and preinstalled apps before claiming deletion; pending update notifications also
retain their package. It commits a deletion generation before calling C++, then
atomically retires metadata and manifest asset references after acknowledgment.
Interrupted deletion resumes, including deletion of 2x icons and localized text.

Keybase lookups use the existing fingerprint endpoint and five-second timeout.
Responses are cached separately from installation success. Proofs retain only
scalar fields with safe Mongo keys and are always labelled `unverified`; Keybase
metadata is not evidence of a verified identity. A newer queued request prevents
an older response from overwriting the cache. The Mongo integration suite tests
this HTTP/JSON path against a local fixture without contacting Keybase.

Standalone fixtures poll their adapter every 1.5 seconds, delivering only
changed typed results to the browser. Closing the subscription stops observation,
not the durable package download. Reconnecting creates a fresh subscription.

Update discovery respects the administrator's app-update setting and configured
index URL. It downloads new versions for review; installing app actions and
upgrading existing grains still require the user's explicit action.

The app gallery's **Most used** section ranks up to six installed apps by their
number of owned and shared grains, with alphabetical ties. Multiple shared links
to the same grain count once; self-shares, trashed grains and suspended grains do
not add to the count. **All apps** has its own search field and starts with the
**Install / from App Market** tile, including when no apps are installed.

### Resource references and incremental lists

Installed action handles bind an account and action selector; `create(title)`
revalidates the installed action and permissions for each call. Obtaining a handle
has no side effects. Creation remains a durable operation with a typed result and
is never automatically replayed.

`ViewReference` is separate from `GrainSession`: obtaining a reference opens no
iframe, and every `open()` creates an independent session lease. Closing one
session does not invalidate the reference or other sessions. The current factory
resolves root grain views. Future sources can return the same interface for
non-root views without requiring a grain ID in the open operation; non-root
backend support and multiple tabs for one grain are not implemented here.
Metadata lists contain no capabilities or session credentials. Public shared-link
viewing retains its separate bootstrap and identity-choice boundary.

Grain and notification observers, including the shell summary, deliver changed
rows with removed keys and complete ordered page membership. Each subscription
starts with a reset at revision 1 and increments its own revision after each
acknowledged callback. Page boundaries, totals and query filters retain their
existing semantics. Reordering does not retransmit unchanged row data. The client
validates updates before committing its cache and starts a new cache on reconnect
or query changes. Typed query failures, explicit cancellation, and terminal
subscription failure reporting remain in place. The internal Meteor bridge still
projects full pages; this change reduces browser RPC traffic, not bridge traffic.
Streaming HTTP package and image uploads are unchanged.

Validation for this revision: the full Rust-shell suite passed 18 Rust and 73
frontend/browser tests; the subsequent focused run passed all 32 tests including
additional action-handle cleanup and reusable-view/cross-account regressions.
Svelte/TypeScript checks passed, `make fast` succeeded, and the isolated packaged
server passed 100 grain/session assertions and 18 authentication/query assertions.
Deploy the updated bundle and reload the frontend together; there is no wire
compatibility layer for the removed root creation/opening methods or full-list
observer payloads.

### Opening an existing owned grain

1. The browser calls `ViewReference.open()` over the Rust shell RPC WebSocket.
   In a Mongo transaction Rust checks the linked login, grain ownership, trash,
   suspension, and quota. It creates a session bound to the grain’s existing
   owner identity and returns a `GrainSession` capability and a wildcard iframe
   URL. The `ro-` cookie prefix selects the native app router.
2. The iframe visits `/_sandstorm-init` on the app host. The C++ gateway sets
   the HTTP-only app cookie and redirects to the requested path. It obtains
   the app router over its private Unix RPC connection to the Rust shell.
   When the app request arrives, Rust rechecks authority and the iframe origin.
3. Rust calls the C++ backend’s `startGrain()` with the package’s continue
   command. The backend starts or reuses the supervisor. Rust gets the main
   view, reads the app’s declared permissions, and calls `UiView.newSession()`
   with the owner profile, identity, permissions, and tab ID. The gateway
   caches the resulting revocable `WebSession` and translates iframe HTTP
   and WebSocket requests into app RPC calls.
4. The gateway releases the loading handle on the first app response. Rust
   records `hasLoaded` and resolves the browser’s readiness call. Closing the
   tab deletes the lease. A Mongo change stream and the lease expiry govern
   revocation, including disconnecting the dedicated backend RPC connection.

Rust serves the grain public ID, the grain owner's address, and the identified
visitor's current profile and picture URL over the app RPC connection. Public
IDs are assigned once per grain and shared across sessions. Calls to inherited
interfaces such as mail delivery obtain the Meteor session services on demand.
Rust saves, restores, and drops newly issued grain-owned visitor and Powerbox
identity tokens. A restored identity checks its saved grant chain when reading
the profile or saving a descendant. For `getIdentityId`, the supervisor-bound core supplies the calling grain ID
and the identity capability to Rust. Rust consumes a proof sealed for that call
and applies the same grain-specific identity mapping used when opening sessions.
Owners and signed-in recipients manage their own direct
grants in Rust. The native app router handles owner and recipient grain-list
sessions. Shared-link app sessions use the same native router with an `rs-` cookie. Rust proves
the permissions of the presented webkey for both anonymous and identified visitors.
Anonymous sessions omit the identity capability and grain identity ID.

Run `RUST_RECOVERY_CASE=cold-owner-open make -C rust-shell test-recovery` after
`make -C rust-shell package-standalone` to exercise this path in a disposable install.
The test closes the warm tab, stops the supervisor, opens the grain, checks the
first response, makes another request, and reuses the cookie after close to
verify that the app is inaccessible.

### Grain first-response readiness

`GrainSession.whenReady()` and `SharedSession.whenReady()` resolve when the
existing gateway loading indicator sets the leased Mongo session's `hasLoaded`
flag. The blocking overlay then disappears, allowing the app to render while
its remaining assets and JavaScript finish loading. The iframe `load` event
remains a fallback for browser/gateway error documents; the existing slow-load
message and manual “Show app” control remain available.

For natively authorized sharing links, Rust watches the gateway session in Mongo, matching
both the server-issued session ID and the link hash. It checks link authority and
guest policy or the revealed login before and after the wait. Closing a shared
tab removes its session row directly. A change to the token chain, guest policy, or revealed login triggers a fresh
Rust permission check on open app connections.

For a signed-in recipient opening from the grain list, Rust proves account access
in the transaction that issues the gateway session. Renewal checks the account
grant again. The `rr-` cookie selects the native app router. Rust starts the
grain under its owner's account and supplies the recipient’s identity and effective
permissions to the app. Mongo changes trigger a fresh permission proof. A changed
mask, lost authority, observation failure, or expired proof disconnects the backend
RPC connection. Powerbox attaches a private bridge lease on demand. Pending readiness RPCs do not retain the
lease. Frontend generation checks prevent a late response from updating a closed
or replacement tab. No readiness signal is accepted from app postMessages.

Validated with 19 Rust tests and 78 frontend/browser tests, including signed-in
and anonymous frames whose scripts are deliberately stalled after the first
response. The fast bundle passed 100 grain-session assertions and 20 packaged
authentication/query/readiness assertions, including real Mongo observation,
initial-ready state, cancellation, and session removal.

### Native account settings

Account credential display, verified/unverified email lists, and primary-email
selection read Mongo directly. The projection follows the existing provider rules
(including GitHub verification flags, Google verified email, and the configurable
LDAP email attribute), deduplicates addresses, and preserves the primary-address
fallback. It never exposes provider tokens or secrets.

Primary-email selection uses the shared authorized transaction boundary and locks
linked credential records against concurrent changes. Only a verified address
currently attached to the account may be selected. Reads and primary selection
work with Meteor stopped. email-code verification for linking and link publication are native. Unlinking and
login-permission changes are native authorized transactions: they require account
ownership, retain at least one login method, and reject login through credentials
shared with another account. Concurrent native edits serialize through the account
and credential records; existing nontransactional Meteor credential linking remains
a separate migration task. Removing a link preserves the credential document and
existing account sessions, matching the previous Rust-shell behavior. The
in-process account RPC test covers reads, primary email selection, credential
promotion, demotion and unlinking. It checks distinct failures for removing the
last login and attempting to unlink a credential belonging to another account.

### Native credential linking

GitHub, Google, OIDC, SAML and email-code verification run directly in Rust.
Rust reauthorizes the current session and publishes each verified link in one Mongo
transaction. No browser RPC accepts a raw credential ID as proof.
A lost provider-verification response requires fresh verification; operations are
never automatically replayed.

The transaction preserves shared credentials as non-login credentials, rejects
credentials used by another nonempty account, and retires eligible unused accounts
atomically with the new link. `Backend.deleteUser` currently does nothing, so no
backend effect is needed for that retirement. Demo conversion respects the server's
allow-uninvited policy, adopts the verified credential profile, and makes the demo
credential non-login and durable in the same transaction. Native credential writes
share a credential lock; legacy main-shell linking and Powerbox still use their
existing implementation and are separate migration work.

The account RPC test verifies a scoped email code, rejects invalid and replayed
codes, and checks the saved link changes. The installed recovery test checks
SMTP delivery and the verification link with Meteor stopped. Provider tests verify the
OAuth/SAML private handoff and confirm it does not publish an account link. Mongo
tests cover account binding, duplicates, shared credentials, unused-account
retirement, and demo policy/conversion.

Email linking consumes the existing `sha-256` code digest with its existing one-hour
expiry and publishes the credential link in one authorized Mongo transaction. It
respects the email-login setting and serializes against disabling it. A failed
link rolls back code consumption; a committed link consumes the code exactly once,
including concurrent attempts from separate sessions. Other issued codes remain
valid. The code itself is never stored or logged. Powerbox email verification still uses its existing owner.

### Native login-method discovery

`GET /auth/options` reads enabled providers directly from Mongo and returns only
boolean method flags. It works without a login session or a running Meteor process.
Account settings use the same configuration projection. Each request sees current
settings; failures do not fall back to the Meteor bridge. The response is marked
`no-store` and retains the existing secure, HttpOnly, SameSite flow cookie.

The `devAccounts` setting overrides the bundled `ALLOW_DEV_ACCOUNTS` default,
including an explicit false override. The monitor passes that default as
`RUST_SHELL_ALLOW_DEV_ACCOUNTS` (also available to standalone development runs).
Removing the setting restores the configured default. Advertising a method does
not authorize sign-in: the authentication handlers still enforce their own policy.
The installed recovery gate checks anonymous discovery and changed settings with
Meteor stopped; Mongo tests check parity with private account settings.

### Native account verification email

`Account.sendEmail` now reserves a verification code in Mongo and sends it directly
through SMTP, without Meteor. The authorized transaction checks the email-login
setting and organization policy for new credentials, stores only the code digest,
and preserves the existing allowance of three pending codes. Expired codes are
pruned during issuance, so this works without Meteor's periodic collector.

The transport reads `smtpConfig` and `serverTitle`, with the same `MAIL_URL`
fallback as the main shell. It preserves the existing SMTP policy: implicit TLS
on port 465, opportunistic STARTTLS elsewhere, and support for self-signed mail
servers. Delivery is never automatically retried. SMTP failures return a typed
`externalServiceFailed` result with safe, actionable text. Failure removes only the code
issued by that attempt, leaving earlier codes usable. Browser disconnects do not
cancel an already-started delivery or its cleanup.

Pending codes from before the scoped-code upgrade must be requested again.
Each new code is valid only for its original operation. Account links also bind the
target account and login permission. Powerbox verification binds the request.

Messages link directly to the Rust account page. The email address, code, account,
and requested login permission travel in the URL fragment, which the page clears
on opening. The page rejects a different signed-in account and requires explicit
confirmation before consuming the code and linking the credential.

The disposable recovery suite verifies delivery with Meteor stopped, authenticated
STARTTLS, failed-delivery cleanup, wrong-account rejection, and confirmation through
the native account page. It uses a local SMTP sink and never sends external mail.

### Native email sign-in

Email code issuance, SMTP delivery, verification, account selection/creation, and
Rust session publication are native. Code consumption and session publication
share one Mongo transaction: a rejected login cannot consume the code, and
concurrent submissions cannot both redeem it. Existing login credentials reopen
their account; credentials linked only for non-login use cannot create a second
account. New accounts receive the same profile defaults and ready preinstalled
apps, without admin or invitation privileges. Suspension, organization policy,
email-login settings, token expiry, and previous-session revocation are checked
before publication. Resume-token hashes use the existing Meteor representation
so existing account revocation still applies.

Email links carry their code in the fragment and require an explicit Sign in
click. The HTTP endpoint retains the same-origin and private flow-cookie checks.
When LDAP quotas apply, Rust refreshes the cache before returning the sign-in response.
Powerbox verification remains separate migration work.

Mongo tests cover new/existing account selection, preinstalled actions,
non-login credentials, suspension, organization policy, disabled email login,
expired codes, previous-session replacement, and concurrent redemption. Installed
browser tests cover native SMTP sign-in for existing and new accounts with Meteor
stopped, CSRF admission, explicit confirmation, and replay rejection.

### Native development-account sign-in

The Rust login endpoint now handles Alice, Bob, Carol, and Dave directly. Their
credential names remain `Alice Dev Admin`, `Bob Dev User`, `Carol Dev User`, and
`Dave Dev User`; existing credentials and their linked accounts are reused.
Only a newly created Alice credential receives the initial admin flag. Logging
in never restores removed privileges or replaces an existing account profile.
New accounts inherit the credential's signup flags and dev profile defaults.

An explicit `devAccounts` setting overrides the bundled default. Invalid names
and caller-supplied privilege fields are rejected. Credential lookup/creation,
organization and suspension checks, account selection/creation, and linked-session
publication share the same transaction used by email sign-in. Credentials that
cannot log in do not produce a replacement account. Previous Rust sessions are
revoked atomically, and no failed transaction is automatically replayed.

The installed recovery suite signs into the original Alice account and checks
that its grain is still visible with Meteor stopped, then exercises the other
named accounts, settings overrides, forged privilege fields, and previous-session
revocation. Mongo tests additionally cover profile/privilege preservation,
suspension, non-login credentials, organization policy, and concurrent logins.

### Native GitHub and Google authentication

Rust owns GitHub and Google sign-in and credential linking, using the existing service configuration
and callback registration. The gateway sends provider-specific `rust_github_` and `rust_google_` callback states
directly to Rust at the existing `/_oauth/github` and `/_oauth/google` URLs; callbacks
from the main shell retain their existing handler.
Attempts are browser/session-bound, single-use, expire after five minutes, and use PKCE S256.
Token exchange and identity lookup run server-side without redirects or mutation retries.
Only each provider's verified email flags confer email verification. Account creation, existing
account selection and credential linking use the shared Mongo transactions and policies.
Existing profile pictures are preserved; new provider credentials currently use an identicon
rather than downloading the provider avatar.

Disposable Mongo tests exercise local GitHub and Google providers through token exchange, identity
lookup, account reuse and linking. Installed recovery tests pause Meteor and exercise the
original callback URL, cancellation, denial, replay and provider disablement without
contacting either provider. Powerbox provider verification remains separate migration work.

Google uses the stable provider ID to reopen accounts even when email changes. Native
credential updates retain an existing refresh token when Google omits a new one,
and preserve hosted-domain metadata for organization membership. The `hd` authorization
parameter is only a hint; admission uses the hosted domain from Google's authenticated
userinfo response. ID tokens are stored as opaque provider data, never decoded as
identity proof. Authorization options such as `prompt`, `login_hint`, `hd`, and
`access_type` are read from service configuration; state, PKCE, scope, response type,
and callback remain server-owned.

The providers share one native attempt lifecycle and transactional credential
publication. Native account OAuth uses typed Rust operations and results directly
behind the Cap'n Proto methods; bridge JSON remains only for unmigrated providers
and standalone test fixtures. Login HTTP endpoints own flow/session cookies and do
not require a Meteor bridge for native providers. Neither native provider falls back to Meteor on failure.
Mongo tests also cover changed Google emails, refresh-token retention, verified-email
flags, and hosted-domain admission, including rejection of email-suffix impersonation.

### Native OpenID Connect authentication

OIDC sign-in and account linking run in Rust with `openidconnect` 4.1.0. Provider
metadata comes directly from the configured Mongo service record; configuring and
discovering a provider remains an administrator workflow. No running Meteor service
is needed to start or finish authentication. The gateway routes `rust_oidc_` states
at the existing `/_oauth/oidc` callback directly to Rust.

The flow supports `client_secret_basic`, `client_secret_post`, and public clients
(`none`), configured scopes plus the required `openid` scope, PKCE S256, and a fresh
nonce. Token verification checks the signature against current JWKS, issuer,
audience, expiry, nonce, authorized party, and access-token hash when supplied.
User-info must have the same subject as the verified ID token. Multiple audiences
require this client's authorized-party claim. JWKS are fetched for each exchange,
so key rotation does not depend on restarting Rust. Requests do not follow redirects
or retry a code exchange. HTTP providers remain supported when the administrator
explicitly configures an HTTP issuer; HTTPS issuers cannot downgrade endpoints.

Rust and Meteor use the verified issuer and subject as the OIDC identity. An existing
credential with both fields keeps its service ID, profile, and account links. A new
identity gets an ID derived from that pair, even when a previous issuer used the same
subject or provider alias. Both shells enforce a unique partial index on the pair.
Refresh tokens survive grants that omit a replacement. An OIDC email address qualifies
as verified only when UserInfo supplies the boolean `email_verified: true`.

**Before upgrading a server with legacy OIDC credentials**, identify accounts whose
linked `services.oidc` records lack an issuer or subject. While the original trusted
provider is still configured, have affected users sign in to their existing accounts,
add an independent login method, and verify that it opens the same account in a
separate browser session. This step is especially important for OIDC-only accounts
and administrators. After upgrading both shells, sign in with that method and use
the account's login settings to link OIDC again. Verify access to the existing grains
before removing the old credential. Signing in directly with an unbound OIDC identity
can create a separate account. If a user has lost access to the original account,
establish ownership through your account recovery process before relinking. A matching
provider alias, email address, or subject from a replacement issuer cannot establish
ownership of the legacy account.

Disposable tests use locally signed RSA tokens, both rotated and deliberately
incorrect signing keys, all three client-authentication methods, issuer/audience/
nonce/expiry/authorized-party failures, access-token substitution, user-info subject
mismatch, missing ID tokens, and redirect rejection. The installed recovery gate
completes signed OIDC sign-in and account linking through the original callback URL
with Meteor paused, then proves that the provider reopens the linked existing account.
The checked-in PEM keys are public test fixtures, never used by the application.

### Native LDAP sign-in and quota lookup

Rust reads the LDAP connection and search settings from Mongo. It searches using
a required read-only search account over LDAPS, then binds as the returned DN
with the submitted password. Only the successful user bind permits account
publication. Both shells identify a credential by its directory namespace and DN.
Directory attributes supply profile fields. The account transaction determines
invitation, organization membership, and administrator privileges.

The LDAP identity form displays the effective namespace. Keep it when moving the
same directory and assign a distinct namespace when connecting a different one.
Without an explicit namespace both adapters derive it from the LDAP URL and base DN.

A legacy credential whose service ID is a bare DN needs an administrator to
confirm its source. Stop authentication on both shells during migration. For
each verified credential, substitute its Mongo ID, original DN, and the intended
directory namespace in the following mongosh commands. The update preserves
the credential ID and all references from accounts. Resolve any existing
scoped credential for the same identity before proceeding.

```js
const credentialId = "<existing credential _id>";
const dn = "<original DN>";
const namespace = "<directory namespace from admin settings>";
const id = "v1:" + require("crypto").createHash("sha256").update(namespace + "\0" + dn).digest("hex");
if (db.users.findOne({ "services.ldap.id": id })) throw Error("Scoped credential already exists");
const result = db.users.updateOne(
  { _id: credentialId, type: "credential", "services.ldap.id": dn },
  { $set: { "services.ldap.id": id, "services.ldap.namespace": namespace, "services.ldap.dn": dn } });
if (result.modifiedCount !== 1) throw Error("Check the credential ID and original DN");
```

LDAPS validates the server certificate and accepts the configured CA bundle.
Directory operations have a ten-second deadline.
Eligible sign-ins and backup restores look up the account's primary email using
its directory mail attribute. A failed lookup or invalid quota leaves the
cached storage quota in place.
