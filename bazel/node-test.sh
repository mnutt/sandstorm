#!/bin/bash
set -euo pipefail
node="$PWD/$1"
export NODE_PATH="$PWD/$(dirname "$(dirname "$2")")"
src="$PWD/$(dirname "$3")"
cp "$src"/{capnp.js,capnp-test.js,test.capnp} capnp.node "$TEST_TMPDIR/"
ln -s "$src" "$TEST_TMPDIR/node-capnp"
cd "$TEST_TMPDIR"
# The upstream suite silently skips its Sandstorm-specific cases without these exports.
"$node" -e 'const c = require("./capnp"); for (const name of ["matchPowerboxQuery", "chacha20"]) {
  require("assert").strictEqual(typeof c[name], "function", name);
}'
exec "$node" capnp-test.js
