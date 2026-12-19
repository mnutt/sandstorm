#!/usr/bin/env bash
# Run one installed browser case against a disposable local instance.
set -euo pipefail
cd "$(dirname "$0")/.."
export RUN_RUST_RECOVERY=1 SANDSTORM_TEST_BUNDLE=$1 SANDSTORM_TESTAPP_PATH=$2
export PORT=9000 MONGO_PORT=9001 SMTP_LISTEN_PORT=9002 SMTP_OUTGOING_PORT=9003 IP_INTERFACE_TEST_PORT=9004
export LAUNCH_URL=https://local.sandstorm.io:9443
SANDSTORM_DIR=$(mktemp -d "$PWD/tests/tmp-sandstorm.XXXXXXXX")
export SANDSTORM_DIR

cleanup() {
  result=$?
  if [[ -x "$SANDSTORM_DIR/sandstorm" ]]; then
    "$SANDSTORM_DIR/sandstorm" stop >/dev/null 2>&1 || true
  fi
  if (( result != 0 )) && [[ -f "$SANDSTORM_DIR/var/log/sandstorm.log" ]]; then
    tail -60 "$SANDSTORM_DIR/var/log/sandstorm.log" >&2
  fi
  rm -rf -- "$SANDSTORM_DIR"
}
trap cleanup EXIT

if [[ -n ${RUST_TEST_TEMPLATE:-} ]]; then
  cp -a --reflink=auto "$RUST_TEST_TEMPLATE/." "$SANDSTORM_DIR/"
else
  OVERRIDE_SANDSTORM_DEFAULT_DIR="$SANDSTORM_DIR" REPORT=no ./install.sh -d -u -r 9443 "$SANDSTORM_TEST_BUNDLE"
fi
cat >> "$SANDSTORM_DIR/sandstorm.conf" <<CONF
IS_TESTING=true
ALLOW_DEMO_ACCOUNTS=true
BASE_URL=$LAUNCH_URL
WILDCARD_HOST=*.local.sandstorm.io:9443
PORT=$PORT
MONGO_PORT=$MONGO_PORT
SMTP_LISTEN_PORT=$SMTP_LISTEN_PORT
MAIL_URL=smtp://127.0.0.1:$SMTP_OUTGOING_PORT
UPDATE_CHANNEL=none
CONF

"$SANDSTORM_DIR/sandstorm" start
for ((i=0; i<240; i++)); do
  if curl -fs --max-time 2 --unix-socket "$SANDSTORM_DIR/var/sandstorm/socket/rust-shell-http" \
      -H "Host: local.sandstorm.io:9443" http://localhost/auth/options >/dev/null; then
    node --test --test-reporter=spec frontend/tests/standalone-recovery.mjs
    exit 0
  fi
  sleep 0.5
done
echo "Timed out waiting for the Rust shell" >&2
exit 1
