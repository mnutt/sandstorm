# Sandstorm with Bazel

On x86-64 Linux, install the system packages listed in the [workflow](../.github/workflows/build.yml)
and Meteor. Run these commands from the repository root.

```sh
make toolchain
(cd shell && meteor node --version)
make native native-test test-app.spk
make fast
```

Make downloads the pinned Bazel binary, uses Chromium Clang, and defaults to optimized builds.
Set `BAZEL=/path/to/bazel` to reuse an existing Bazel 9.1.0 binary. Pass `BAZEL_FLAGS=`
for debug builds. `BUILD=123` sets the release number.

With Bazel or Bazelisk on PATH, the following commands use debug mode and system Clang.
The standalone server and SPK targets can build without Meteor.

```sh
bazel build //:sandstorm //:test-app-spk
bazel build //:native
bazel test //:native-tests
```

Bazel writes outputs under `bazel-bin/`. Make stages them for the existing Meteor, bundle
and browser-test workflows. `make clean` removes staged outputs. Use `bazel clean` to
discard Bazel's build outputs. This prototype targets native Linux builds only.

## Dependencies

A normal clone is enough. No submodule initialization is needed. Old checkouts under
`deps/` can stay in place when switching branches. The build ignores them.

* [MODULE.bazel](../MODULE.bazel) pins archives by revision and digest. BoringSSL provides
  its own module. Local BUILD files describe the pinned Cap'n Proto, libseccomp,
  libsodium and node-capnp sources. The libseccomp overlay uses the two headers in
  `src/libseccomp`.
* Make bootstraps Bazel, verifies its SHA-256, then uses Bazel to fetch the Chromium
  Clang archive. Set `CC=/absolute/path/to/clang` to use another installed compiler.
  Run `make deps` to populate the native dependency cache after installing Meteor.
* To upgrade a dependency, update the revision, archive prefix and checksum together.
  Review changes to the corresponding BUILD file and `MODULE.bazel.lock`. Run
  `make native native-test test-app.spk tests/assets/meteor-testapp.spk fast`.
* Bazel still uses the host sysroot, zlib, flex, bison, Make and shell utilities.
  The addon uses the Node headers and executable from the shell's Meteor release.
  The frontend, npm installs, Meteor test app and final bundle remain Make targets.

## Checking changes

`bazel test //:native-tests` runs four Sandstorm C++ suites and the Node addon test.
The Node test checks the Sandstorm exports, serialization and Powerbox matching.
The upstream RPC example needs extra sample programs and is skipped here.
The full Ekam build also ran tests belonging to dependencies. These are outside the
five-suite comparison. Use `make test` for the existing browser workflow.

See the [local comparison with CMake and Ninja](comparison.md).
