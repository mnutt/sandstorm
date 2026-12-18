#!/bin/bash
# Maintain the paths consumed by Meteor, make-bundle.sh, and the test fixtures.
set -euo pipefail
shopt -s extglob
mkdir -p bin node_modules/{capnp,sandstorm} tmp
install -C -m755 bazel-bin/{sandstorm,spk,sandstorm-http-bridge,capnp,capnpc-c++,capnpc-capnp} bin/
install -C -m755 bazel-bin/capnp.node node_modules/
install -C -m644 bazel-bin/sdk/capnp.js node_modules/
install -C -m644 bazel-bin/sdk/capnp/*.capnp node_modules/capnp/
install -C -m644 src/sandstorm/!(*test*|*-internal).capnp node_modules/sandstorm/
if [[ ! -e tmp/.native ]] || find bin node_modules/{capnp*,sandstorm} -newer tmp/.native -print -quit | grep -q .; then
  touch tmp/.native
fi
