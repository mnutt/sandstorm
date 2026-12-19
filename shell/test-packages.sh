#!/bin/bash

# Runs `meteor test`. The tests run on a fresh isolated Mongo instance.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$SCRIPT_DIR"

preset=${SANDSTORM_CMAKE_PRESET:-dev}
run_build() {
  (cd "$SCRIPT_DIR/.." && \
    cmake --preset "$preset" && \
    cmake --build --preset "$preset" --target shell-env)
}

SKIP_BUILD="no"
handle_args() {
  while getopts "f" opt; do
    case $opt in
      f)
        SKIP_BUILD="yes"
        ;;
      *)
        echo "You can add '-f' to skip the build step"
        exit 1
        ;;
    esac
  done
}
handle_args "$@"

if [ "yes" != "$SKIP_BUILD" ]; then
  run_build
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

export SANDSTORM_NODE_MODULES_DIR="${SANDSTORM_NODE_MODULES_DIR:-$SCRIPT_DIR/../build/$preset/stage/node_modules}"
export NODE_PATH="$SANDSTORM_NODE_MODULES_DIR${NODE_PATH:+:$NODE_PATH}"

meteor test \
  --once \
  --driver-package=meteortesting:mocha \
  --settings "$SETTINGS"
