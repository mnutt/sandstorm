#!/bin/bash
#
# Sandstorm - Personal Cloud Sandbox
# Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
# All rights reserved.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#   http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

set -euo pipefail

RUST_PLAYWRIGHT=false
BUNDLE_PATH=""
SANDSTORM_TESTAPP_PATH=""
THIS_DIR=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")

cleanExit () {
  rc=$1

  if [ $rc -ne 0 ]; then
    echo "Log output: "
    cat "$SANDSTORM_DIR/var/log/sandstorm.log"
  fi

  "$SANDSTORM_DIR/sandstorm" stop

  if "$RUST_PLAYWRIGHT" || [ $rc -eq 0 ]; then
    # Playwright has a fresh directory per run and reports failures above.
    # A failed Nightwatch run keeps its fixed directory until the next run.
    rm -rf "$SANDSTORM_DIR"
  fi

  exit $rc
}

# Parse arguments.
while [ $# -gt 0 ] ; do
  case $1 in
    --rust-playwright)
      RUST_PLAYWRIGHT=true
      ;;
    --no-selenium)
      RUN_SELENIUM="false"
      ;;
    *)
      if [ -n "$SANDSTORM_TESTAPP_PATH" ]; then
        echo "Too many arguments. Please specify Sandstorm bundle and test app SPK as two arguments."
        exit 1
      elif [ -n "$BUNDLE_PATH" ]; then
        SANDSTORM_TESTAPP_PATH=$(readlink -f "$1")
      else
        BUNDLE_PATH=$(readlink -f "$1")
      fi
      ;;
  esac
  shift
done

if [ -z "$BUNDLE_PATH" ] ; then
  echo "No bundle path specified; perhaps you meant to write '$0 sandstorm-0-fast.tar.xz test-app.spk'?"
  exit 1
fi

if [ -z "$SANDSTORM_TESTAPP_PATH" ] ; then
  echo "No test app path specified; perhaps you meant to write '$0 $BUNDLE_PATH test-app.spk'?"
  exit 1
fi

STANDALONE=false
if "$RUST_PLAYWRIGHT" && [[ ${RUN_RUST_RECOVERY:-} == 1 && ${RUST_TEST_INTEROP:-} != 1 ]]; then
  STANDALONE=true
  NODEJS=node
else
  METEOR_DEV_BUNDLE=$("$THIS_DIR/../find-meteor-dev-bundle.sh")
  NODEJS="$METEOR_DEV_BUNDLE/bin/node"
  NPM="$METEOR_DEV_BUNDLE/bin/npm"

  export PATH="$THIS_DIR/node_modules/.bin:$METEOR_DEV_BUNDLE/bin:$PATH"
fi

# We'll use this env var from the tests.
export SANDSTORM_TESTAPP_PATH
export SANDSTORM_TEST_BUNDLE="$BUNDLE_PATH"

cd "$THIS_DIR"

if "$RUST_PLAYWRIGHT"; then
  PLAYWRIGHT_ARGS=()
  case "${PACKAGE_TEST:-}" in
    "") ;;
    auth|tests/rust-auth.js|tests/rust-credential-linking.js) PLAYWRIGHT_ARGS+=(--test-name-pattern="Installed authentication") ;;
    server) PLAYWRIGHT_ARGS+=(--test-name-pattern="Installed (server method|backend restore|Meteor translation)") ;;
    observation|tests/rust-shell.js) PLAYWRIGHT_ARGS+=(--test-name-pattern="Installed Mongo observation") ;;
    grain|tests/rust-grain-session.js) PLAYWRIGHT_ARGS+=(--test-name-pattern="Installed grain sessions") ;;
    *) echo "Unknown packaged Rust shell test: $PACKAGE_TEST" >&2; exit 1 ;;
  esac
else
  "$NPM" install
fi

# run-tests.sh starts the ChromeDriver supplied by the chromedriver npm package.

export SANDSTORM_DIR=$THIS_DIR/tmp-sandstorm
export OVERRIDE_SANDSTORM_DEFAULT_DIR=$SANDSTORM_DIR
# Picking some fixed ports because email tests are being flaky with system-assigned ports and we
# don't do parallel tests yet anyway.
export PORT=9000
export MONGO_PORT=9001
export SMTP_LISTEN_PORT=9002
export SMTP_OUTGOING_PORT=9003
export IP_INTERFACE_TEST_PORT=9004
TEST_HOST=local.sandstorm.org
if "$RUST_PLAYWRIGHT"; then
  TEST_HOST=local.sandstorm.io
fi
export LAUNCH_URL="http://$TEST_HOST:$PORT"

if "$RUST_PLAYWRIGHT"; then
  SANDSTORM_DIR=$(mktemp -d "$THIS_DIR/tmp-sandstorm.XXXXXXXX")
  export OVERRIDE_SANDSTORM_DEFAULT_DIR=$SANDSTORM_DIR
else
  rm -rf "$SANDSTORM_DIR"
fi
if "$RUST_PLAYWRIGHT" && [ -n "${RUST_TEST_TEMPLATE:-}" ]; then
  cp -a --reflink=auto "$RUST_TEST_TEMPLATE/." "$SANDSTORM_DIR/"
elif "$STANDALONE"; then
  ../install.sh -d -u -r 9443 "$BUNDLE_PATH"
else
  ../install.sh -d -u "$BUNDLE_PATH"
fi

if "$STANDALONE"; then
  echo 'RUST_SHELL_PORT=9444' >> "$SANDSTORM_DIR/sandstorm.conf"
  LAUNCH_URL="https://$TEST_HOST:9443"
  WILDCARD_HOST="*.$TEST_HOST:9443"
else
  WILDCARD_HOST="*.$TEST_HOST:$PORT"
fi
echo "IS_TESTING=true
ALLOW_DEMO_ACCOUNTS=true
BASE_URL=$LAUNCH_URL
WILDCARD_HOST=$WILDCARD_HOST
PORT=$PORT
MONGO_PORT=$MONGO_PORT
SMTP_LISTEN_PORT=${SMTP_LISTEN_PORT}
MAIL_URL=smtp://127.0.0.1:${SMTP_OUTGOING_PORT}
UPDATE_CHANNEL=none
" >> "$SANDSTORM_DIR/sandstorm.conf"

"$SANDSTORM_DIR/sandstorm" start

echo -n "Waiting for sandstorm to start."
COUNT=0
ready() {
  if "$STANDALONE"; then
    curl -fs --max-time 2 --unix-socket "$SANDSTORM_DIR/var/sandstorm/socket/rust-shell-http" \
      -H "Host: $TEST_HOST:9443" http://localhost/auth/options
  else
    curl -s localhost:$PORT
  fi
}
while ! ready > /dev/null; do
  if [ "$COUNT" -gt 600 ]; then  # wait 60 seconds for server to start
    echo "Sandstorm failed to start"
    cleanExit 1
  fi
  COUNT=$(($COUNT+1))
  echo -n .
  sleep .1
done;
echo

if "$STANDALONE"; then
  status=0
  "$NODEJS" --test --test-reporter=spec ../rust-shell/frontend/tests/standalone-recovery.mjs || status=$?
  cleanExit "$status"
fi

echo -n "Waiting for front-end runtime to be ready."
COUNT=0
while ! curl -sf "$LAUNCH_URL/apps" | grep -q "__meteor_runtime_config__"; do
  if [ "$COUNT" -gt 1800 ]; then  # wait up to 180 seconds for front-end startup/migrations
    echo "Sandstorm front-end failed to become ready"
    cleanExit 1
  fi
  COUNT=$(($COUNT+1))
  echo -n .
  sleep .1
done
echo

set +e

export RUN_XFAIL="${RUN_XFAIL:-false}"
if "$RUST_PLAYWRIGHT"; then
  "$NODEJS" --test --test-reporter=spec "${PLAYWRIGHT_ARGS[@]}" ../rust-shell/frontend/tests/installed.mjs
else
  "$NPM" test
fi

cleanExit $?
