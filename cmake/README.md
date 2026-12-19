# Building Sandstorm with CMake

The optional Linux build uses CMake 3.25 or later, Ninja and checksum-verified
source archives. Run these commands from the repository root.

```sh
(cd shell && meteor node --version)
cmake --preset dev
cmake --build --preset dev
ctest --preset dev
```

Configuration downloads a checksum-verified Chromium Clang toolchain.

Build `stage-native` to stage binaries, schemas and the Meteor Node addon in
`build/dev/stage`. Configure with `-DSANDSTORM_BUILD_NODE_CAPNP=OFF` to skip Meteor.

Use `cmake --build --preset dev --target shell-build` to build the Meteor shell.
Other targets include `dev-shell`, `lint`, `typecheck` and `shell-env`.

Use `package-fast` or `package` to assemble the shell, server and pinned MongoDB
runtime into a tarball under `build/dev/packages`. Use `release-gate-update-signature`
to check update signature handling against the assembled bundle.

Build `test-app-spk`, `meteor-testapp-spk` and `test-environment` to prepare
for browser tests. Run `system-test` for the suite or `release-gate-upgrade-308`
for the upgrade test. The VM suite is available as `installer-test`.

The Make build still needs submodules. CMake downloads native sources from
`cmake/pins` without using Git. Test the committed CMake build without
submodules using `python3 cmake/tests/incremental.py`.
