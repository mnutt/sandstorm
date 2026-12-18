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
