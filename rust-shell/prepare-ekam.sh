#!/usr/bin/env bash
# Ekam scans everything under src. Give each build its own view of the sources
# so we can patch individual files without editing the pinned submodules.
set -euo pipefail
root=$PWD
mkdir -p build/rust
cd build/rust
ln -sfn "$root"/{deps,hack,keys,localedata-C} .

# Keep the source links live and exclude the Node addon.
rm -rf src
mkdir -p src/{capnp,kj/compat}
ln -s "$root"/src/{bpf_asm,ekam-rules,joyent-http,libseccomp,openssl,sandstorm,sodium} src/
ln -s "$root/rust-shell/fixture/native" src/rust-tests
shopt -s extglob
ln -s "$root"/src/capnp/!(rpc.c++) src/capnp/
ln -s "$root"/src/kj/!(compat) src/kj/
ln -s "$root"/src/kj/compat/!(http.c++) src/kj/compat/
patch -o src/capnp/rpc.c++ "$root/src/capnp/rpc.c++" -i "$root/rust-shell/patches/CapnpRpcLoopback.patch"
patch -o src/kj/compat/http.c++ "$root/src/kj/compat/http.c++" -i "$root/rust-shell/patches/KjWebSocketShutdown.patch"
