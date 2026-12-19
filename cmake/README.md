# Building Sandstorm with CMake

The optional Linux build uses CMake 3.25 or later, Ninja and the existing
submodules. Run these commands from the repository root.

```sh
git submodule update --init
cmake --preset dev
cmake --build --preset dev --target capnp_tool sandstorm_seccomp sandstorm_libsodium_external
```

Configuration downloads a checksum-verified Chromium Clang toolchain.
