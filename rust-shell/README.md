# Standalone Rust shell

The [Cargo workspace](../Cargo.toml) is at the repository root. The
[Svelte frontend](../frontend) lives alongside [the Rust crates](../crates).
This directory contains Make targets, native fixtures, patches and test scripts.
The Rust server handles sign-in, sessions, sharing, Powerbox requests, administration
and background work. It talks directly to MongoDB and the native Sandstorm services.

## Build

From the root of the repository on Linux, run

```sh
git submodule update --init --recursive
make rust-fast
```

The archive is `build/rust/sandstorm-0-fast.tar.xz` for the default `BUILD=0`.
Use `PARALLEL=4` to limit native compilation or `CARGO_BUILD_JOBS=4` to limit Cargo.

The local Cargo profile optimizes dependencies and builds the repository and
server incrementally without optimization. The first build populates
`target/local`. Use `make rust-fast RUST_PROFILE=release` for an optimized
bundle. The full test suite uses the release profile.

Use the usual native Sandstorm build tools, including GNU Make, a C++17 compiler,
the BoringSSL build dependencies, patch, pkg-config, zip, unzip, bsdtar, xz,
strace, GnuPG and OpenSSL 3. Also install stable Rust, Node.js 22 with npm and
the Cap’n Proto compiler and development libraries. The
[CI workflow](../.github/workflows/rust-shell.yml) uses Cap’n Proto 1.5.0.

Make drives Ekam, Cargo and the frontend build. The Rust target stages a separate
Ekam source tree in `build/rust` to apply the Cap’n Proto and KJ fixes without
modifying the pinned submodules. Node.js builds the frontend and runs browser
tests. The installed server uses the compiled assets in `rust-shell/dist`.

The default `make fast` still builds the Meteor shell. The two bundles have
separate native outputs. Building Rust needs no Meteor installation, Meteor
packages, Sass sources from `shell/` or Node addon.

## Development builds

Use `make -C rust-shell build` to build the debug server and frontend. Make reuses
the compiled assets for Rust-only edits. For fast feedback from the repository
root, use `cargo check --locked -p sandstorm-rust-shell` or select an individual
library with `-p`. To rebuild just the local server without bundling, run
`cargo build --profile local --locked -p sandstorm-rust-shell`. Add
`--timings` to see which packages rebuilt.

| Package | Source | Responsibility |
| --- | --- | --- |
| `sandstorm-backend-schema` | [backend-schema](../crates/backend-schema) | Generates bindings for the native Sandstorm interfaces |
| `sandstorm-schema` | [schema](../crates/schema) | Generates browser and test fixture bindings |
| `sandstorm-model` | [model](../crates/model) | Shared application values, launch commands and read models |
| `sandstorm-backend` | [backend](../crates/backend) | Private backend connection and supervisor, backup, package and log operations |
| `sandstorm-rpc` | [rpc](../crates/rpc) | Browser protocol checks, subscriptions and list updates |
| `sandstorm-repository` | [repository](../crates/repository) | MongoDB persistence, account providers and shared application contracts |
| `sandstorm-rust-shell` | [server](../crates/server) | Server executable, application policy and RPC handlers |

The server links the repository as a library. The Rust test harness also needs
private fixtures from both crates, so it compiles their modules together. Run
`cargo test --locked -p sandstorm-rust-shell repository::` for repository tests.

The two schema packages run independent build scripts. Changing the browser
protocol leaves the generated native bindings and backend client cached.
The frontend generates TypeScript bindings from the same [browser schemas](../crates/schema).

## Run a development server

For a fresh, unprivileged development installation, choose an unused directory and
ports. This example enables development accounts and is intended for local use.

```sh
export OVERRIDE_SANDSTORM_DEFAULT_DIR="$HOME/sandstorm-rust"
REPORT=no ./install.sh -d -u -r 9443 "$PWD/build/rust/sandstorm-0-fast.tar.xz"
"$OVERRIDE_SANDSTORM_DEFAULT_DIR/sandstorm" start
"$OVERRIDE_SANDSTORM_DEFAULT_DIR/sandstorm" install-certificate fullchain.pem private-key.pem
```

Use a certificate that covers the configured base hostname and wildcard host.
Open the HTTPS URL printed by the installer. The `-r` option sets
`RUST_SHELL_ONLY=yes`, the HTTPS port, base URL and wildcard host. The gateway
sends shell traffic to the Rust process through a private Unix socket.

For live frontend changes, set `RUST_SHELL_DEV_PORT=5173` in the development
installation's `sandstorm.conf`, restart it and run `make -C rust-shell dev`
on the same machine. Continue using the installed HTTPS URL. Remove the setting
and restart to return to the bundled assets.

## Testing Web Push

Use the HTTPS installation with MongoDB. The Rust shell stores its own VAPID
key and ties subscriptions to signed-in sessions. Enable push again after
switching from the Meteor shell. Reinstall older grain shortcuts to pick up
the new pinned launch URL.

1. On iOS, add Sandstorm to the Home Screen and launch it there. Open the
   notification bell and choose **Enable Push**. In a desktop browser, use
   **Account → Push notifications** to register and turn on grain activity.
2. Under **Advanced push tests**, send a test to this device or all your
   devices. Provider acceptance does not confirm that the OS displayed it.
3. Install a grain from its own pin page and enable push from its bell.
   Leave the main app set to **All grains except active pins**. That choice
   applies across devices signed in to the same account.
4. Close both windows. Have another account comment in the shared grain.
   Check for one alert on the pin, open it, and verify the grain and unread
   count. Mark the notification read to clear it from both inbox counts.

Full previews can show message text on the lock screen. Select **Summary**
or **Private** to reduce what appears. Badge updates while closed depend
on platform support. Administrators can disable Web Push under Networking.

## Scope

- The Rust shell has no sign-in handoff or Powerbox fallback to another shell.
  Payment sources, payment acceptors, billing configuration and referral credits
  are unsupported. Unsupported payment queries return no matching options.
- Existing database names and token formats are retained where needed to read
  Sandstorm data. Account operations still guard against deleting accounts with
  an existing billing relationship. The Rust server cannot manage that relationship.
- Test against a separate installation. For accounts with old OIDC records that
  lack an issuer or subject, verify an independent login method first. Relink OIDC
  from the existing account to avoid creating a separate account.
- The [Nightwatch coverage inventory](nightwatch-coverage.md) lists the
  standalone equivalents and gaps in coverage.

## Tests

Run `make test-rust-shell` from the repository root for the full suite. This
builds the bundle and test app, runs native checks, Rust and browser tests,
and starts temporary installations for bootstrap and recovery. Installed tests
require an unprivileged user, user namespaces, bubblewrap, Python 3 and Chromium.
Set `CHROMIUM` if the browser is outside `/usr/bin/chromium`. Keep ports
9000–9004 and 9443 free while running the installed tests.

For shorter runs, use the following targets from the repository root.

| Command | Coverage |
| --- | --- |
| `make -C rust-shell test` | Rust unit tests, formatting, Clippy, frontend checks, browser tests and the C++ RPC fixture |
| `make -C rust-shell package-standalone` | Build the standalone archive and test app |
| `make test-rust-native` | Native tests, including fixtures requiring a private /var |
| `make -C rust-shell test-mongo` | Disposable replica sets using the packaged mongod |
| `make -C rust-shell test-standalone-bootstrap` | Installer, first boot, restart, credential recovery and incomplete update rejection |
| `make -C rust-shell test-recovery RUST_RECOVERY_CASE=powerbox` | Installed Powerbox flows, including unsupported payment queries |

Build `package-standalone` before invoking individual database or recovery cases.
List the named cases with `node frontend/tests/recovery-cases.cjs`.
The unnamed recovery run covers the general restart and update workflow.
The lightweight browser suite uses an in-memory test service in
[`frontend/tests/fixtures`](../frontend/tests/fixtures). The supervisor clears the fixture environment, and
the Rust server rejects a test bridge paired with a database connection.
