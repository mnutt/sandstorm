#!/bin/bash

# Runs `meteor test`. The tests run on a fresh isolated Mongo instance.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$SCRIPT_DIR"

run_build() {
  (cd "$SCRIPT_DIR/.." && make shell-env)
  cd "$SCRIPT_DIR"
}

SKIP_BUILD="no"
CHECK_LEAN="no"
handle_args() {
  while getopts "fl" opt; do
    case $opt in
      f)
        SKIP_BUILD="yes"
        ;;
      l)
        CHECK_LEAN="yes"
        ;;
      *)
        echo "Usage: $0 [-f] [-l]  (-f skips build, -l checks the Lean specifications)"
        exit 1
        ;;
    esac
  done
}
handle_args "$@"

if [ "yes" != "$SKIP_BUILD" ]; then
  run_build
fi

if [ "$CHECK_LEAN" = "yes" ]; then
  LEAN_DIR=$(mktemp -d)
  export SANDSTORM_LEAN_PERMISSIONS="$LEAN_DIR/permissions.json"
  export SANDSTORM_LEAN_LIFECYCLE="$LEAN_DIR/lifecycle.json"
  trap 'rm -f -- "$SANDSTORM_LEAN_PERMISSIONS" "$SANDSTORM_LEAN_LIFECYCLE"; rmdir "$LEAN_DIR"' EXIT
  node "$SCRIPT_DIR/../lean/compare.mjs" --export "$SANDSTORM_LEAN_PERMISSIONS"
  node "$SCRIPT_DIR/../lean/check-lifecycle.mjs" --export "$SANDSTORM_LEAN_LIFECYCLE"
  node "$SCRIPT_DIR/../lean/check-powerbox.mjs"
fi

SETTINGS=$(mktemp)

cat > $SETTINGS << __EOF__
{
  "public": {
    "buildstamp": "[local dev front-end]",
    "allowDemoAccounts": true,
    "allowDevAccounts": true,
    "allowUninvited": ${ALLOW_UNINVITED:-false},
    "isTesting": true,
    "wildcardHost": "*.local.sandstorm.org"
  }
}
__EOF__

# Work-around for problem where Meteor's bundled npm prefers the system gyp
# over its own bundled version, and the system gyp doesn't work.
export PYTHONPATH=$("$SCRIPT_DIR/../find-meteor-dev-bundle.sh")/lib/node_modules/npm/node_modules/node-gyp/gyp/pylib

# Terrible hack: Make capnp.node available to tests.
rm -f /tmp/node_modules
ln -s "$(dirname "$PWD")/node_modules" /tmp/node_modules

meteor test \
  --once \
  --driver-package=meteortesting:mocha \
  --settings "$SETTINGS"
