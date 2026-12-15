# Building Sandstorm

Use Linux, CMake 3.25 or newer, Ninja, and Meteor. The [CI workflow](../.github/workflows/build.yml)
lists the system dependencies. Run these commands from the repository root.

## Development

Fetch the submodules, install the pinned Clang toolchain, and download the shell's Meteor release.

```sh
make toolchain
(cd shell && meteor node --version)
cmake --preset dev
cmake --build --preset dev
ctest --preset dev
```

Outputs go in `build/dev`. Rerun the build after edits. Reconfigure after adding or removing
shell source files. To build without Meteor, pass `-DSANDSTORM_BUILD_NODE_CAPNP=OFF` when configuring.

## Common targets

Run `cmake --build --preset dev --target <target>`. You can specify several targets together.

| Target | Purpose |
| --- | --- |
| `stage-native` | Stage binaries, schemas, and the Node addon in `build/dev/stage`. |
| `shell-env` | Install npm dependencies, generate assets, and stage native files. |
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
