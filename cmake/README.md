# Building Sandstorm

Use Linux, CMake 3.25 or newer, Ninja, and Meteor. The [CI workflow](../.github/workflows/build.yml)
lists the system dependencies. Run these commands from the repository root.

## Development

Configuration downloads the pinned Chromium Clang and checksum-verified source archives.
Start by downloading the shell's Meteor release.

```sh
(cd shell && meteor node --version)
cmake --preset dev
cmake --build --preset dev
ctest --preset dev
```

Outputs go in `build/dev`. Rerun the build after edits.
To build without Meteor, pass `-DSANDSTORM_BUILD_NODE_CAPNP=OFF` when configuring.

For interactive development, run `cmake --build --preset dev --target dev-shell`.
This requires a local Sandstorm installation with development access. To pass
Meteor arguments, build `shell-env` and run `sandstorm dev-shell` from the
repository root. Direct invocation uses `build/dev/stage/node_modules` by default.

Run `python3 cmake/tests/incremental.py` from the repository root to check rebuilds,
packaging, and release configuration guards. It builds a temporary copy of the
committed `HEAD`, so commit changes before checking them. Set `TMPDIR` to a
filesystem with room for a full build. The script defaults to eight build jobs
unless you set `CMAKE_BUILD_PARALLEL_LEVEL`.

## Common targets

Run `cmake --build --preset dev --target <target>`. You can specify several targets together.

| Target | Purpose |
| --- | --- |
| `stage-native` | Stage binaries, schemas, and the Node addon in `build/dev/stage`. |
| `shell-env` | Install npm dependencies, generate assets, and stage native files. |
| `dev-shell` | Stage the addon and start the installed `sandstorm dev-shell` from the repository root. |
| `shell-build`, `shell-build-debug` | Build the Meteor shell. |
| `lint`, `typecheck` | Check the shell. |
| `test-app-spk`, `meteor-testapp-spk` | Build test packages in `build/dev/packages`. |
| `system-test` | Build the server and test packages and run the [browser tests](../tests/README.md). |
| `installer-test` | Run the [VM installer tests](../installer-tests/README.md). |
| `bundle` | Assemble the server in `build/dev/bundle`. |
| `package-fast`, `package` | Create a development or fully compressed archive in `build/dev/packages`. |
| `install-local`, `update-local` | Install or update a local server from the fast archive. |
| `clean` | Remove build outputs for the selected preset. |
| `clean-frontend` | Remove shared npm and Meteor dependencies. Stop other frontend builds first. |

The `release` preset uses the same Clang toolchain with optimizations enabled.
The `ci` preset uses system Clang and ccache. Each preset writes to its own `build/<preset>` directory.

## Dependencies

A plain clone is sufficient. CMake verifies the archives pinned in
`cmake/pins/` and caches downloads under `build/downloads/native` and
`build/downloads/runtime`. To upgrade a dependency, verify the intended
upstream commit or release, download its archive, and compare its SHA-256
with the upstream digest when available. Update the revision or URL and
digest together in the relevant pin file. For Chromium Clang update the
version and digest in `cmake/ChromiumClang.cmake`. Configure a fresh build,
run CTest and build the packages before committing the new pins.

To work on a dependency locally, configure with an absolute source path such as
`-DFETCHCONTENT_SOURCE_DIR_CAPNPROTO=/path/to/capnproto`. For local libsodium
sources CMake calls Make to check for edits on each build. The signed
release script rejects local source overrides.
`cmake/ChromiumClang.cmake` pins the Linux x86-64 compiler for dev and release.

## Incremental builds and CI

Editing a schema or embedded HTML regenerates all Sandstorm schemas in one
compiler invocation. The shell depends on the
staged Node addon and schemas. A server-only edit can reuse the Meteor
build and its production dependencies. CMake checks for added or removed
shell sources on the next build.

* `mongo-runtime` prepares the six database binaries from five verified
  archives. Source and runtime downloads are shared between presets.
* `shell-runtime` and `meteor-testapp-runtime` install production dependencies
  after each Meteor build. Keep both apps on the same Meteor release because
  the Node addon and runtime installation use the shell's toolchain.
* `test-environment` prepares the test npm install, pinned Chrome and driver,
  and the three ssjekyll fixtures. CI builds it alongside the packages.
  `system-test` uses the existing runner, which
  installs a temporary server and runs the suites on every invocation.

For a local repeatability check, run the following command twice. The second
build should have no work after any generated source lists are refreshed.

```sh
cmake --build --preset dev --target all package-fast test-app-spk meteor-testapp-spk test-environment
```

CI restores verified source and runtime archives, browser tools, fixtures,
npm downloads, Meteor caches, libsodium and ccache. Ninja build trees and
test results stay local to each runner.
