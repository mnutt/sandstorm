#!/usr/bin/env bash
# Exercise a fresh installation, including the crash boundary after Mongo creates the first user.
set -euo pipefail
if (( EUID == 0 )); then echo "Run the disposable installer test as an unprivileged user." >&2; exit 1; fi
project=$(cd "$(dirname "$0")/../../.." && pwd)
bundle=${SANDSTORM_NATIVE_BUILD_DIR:-$project/build/dev}/packages/sandstorm-0-fast.tar.xz
work=$(mktemp -d)
instance=$work/sandstorm
cleanup() {
  result=$?
  if [[ -x "$instance/sandstorm" ]]; then
    "$instance/sandstorm" stop >/dev/null 2>&1 || true
  fi
  if (( result != 0 )) && [[ -f "$instance/var/log/sandstorm.log" ]]; then
    tail -80 "$instance/var/log/sandstorm.log" >&2
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
read -r http https mongo smtp < <(python3 - <<'PY'
import socket
sockets = [socket.socket() for _ in range(4)]
for s in sockets: s.bind(("127.0.0.1", 0))
print(*(s.getsockname()[1] for s in sockets))
PY
)
OVERRIDE_SANDSTORM_DEFAULT_DIR="$instance" REPORT=no MONGO_PORT="$mongo" \
  "$project/install.sh" -d -u -p "$http" -r "$https" "$bundle" >/dev/null
grep -Fxq RUST_SHELL_ONLY=yes "$instance/sandstorm.conf"
grep -Fxq "BASE_URL=https://local.sandstorm.org:$https" "$instance/sandstorm.conf"
grep -Fxq "WILDCARD_HOST=*.local.sandstorm.org:$https" "$instance/sandstorm.conf"
cat >> "$instance/sandstorm.conf" <<CONF
SMTP_LISTEN_PORT=$smtp
MAIL_URL=invalid-initial-url
ALLOW_DEV_ACCOUNTS=no
UPDATE_CHANNEL=none
CONF
if [[ ${RUST_TEST_INTEROP:-} == 1 ]]; then
  mv "$instance/latest/bin/node" "$instance/latest/bin/node.disabled"
  mv "$instance/latest/programs" "$work/meteor-programs"
else
  for path in bin/node programs node_modules sandstorm-main.js; do
    test ! -e "$instance/latest/$path" || { echo "Unexpected Meteor artifact: $path" >&2; exit 1; }
  done
fi
mv "$instance/latest/bin/mongosh" "$instance/latest/bin/mongosh.disabled"
start() {
  "$instance/sandstorm" start
  for ((i=0; i<240; i++)); do
    if curl -fsS --max-time 2 --unix-socket "$instance/var/sandstorm/socket/rust-shell-http" \
        -H "Host: local.sandstorm.org:$https" http://localhost/auth/options > "$work/options" 2>/dev/null; then
      python3 -c 'import json,sys; assert isinstance(json.load(sys.stdin), dict)' < "$work/options"
      return
    fi
    sleep .25
  done
  return 1
}
# Simulate a first boot killed while writing the replica-set key, before password setup.
test ! -e "$instance/var/mongo/keyfile"
test ! -e "$instance/var/mongo/passwd"
(umask 077; echo partial > "$instance/var/mongo/keyfile.pending")
start
test ! -e "$instance/var/mongo/keyfile.pending"
grep -Fq "Ignoring invalid initial MAIL_URL" "$instance/var/log/sandstorm.log"
test "$(stat -c %a "$instance/var/mongo/keyfile")" = 600
LC_ALL=C grep -Eq '^[0-9a-f]{1024}$' "$instance/var/mongo/keyfile"
cp "$instance/var/mongo/keyfile" "$work/original-keyfile"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=local.sandstorm.org' \
  -addext 'subjectAltName=DNS:local.sandstorm.org,DNS:*.local.sandstorm.org' \
  -keyout "$work/key.pem" -out "$work/fullchain.pem" 2>/dev/null
(cd "$work" && "$instance/sandstorm" install-certificate fullchain.pem key.pem)
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$work/wrong.pem"
if "$instance/sandstorm" install-certificate "$work/fullchain.pem" "$work/wrong.pem"; then exit 1; fi
origin="https://local.sandstorm.org:$https"
check_https() {
  curl --silent --show-error --fail --retry 10 --retry-all-errors --retry-delay 1 \
    --noproxy '*' --resolve "local.sandstorm.org:$https:127.0.0.1" --cacert "$work/fullchain.pem" \
    "$origin/auth/options" >/dev/null
}
check_https
SANDSTORM_TEST_CONTROL="$instance/sandstorm" node "$project/rust-shell/frontend/tests/standalone-setup.mjs" "$instance/sandstorm" "$origin" "$work/fullchain.pem" "$work/key.pem"
# The local CLI validates the provider via the Rust capability, even without npm.
"$instance/sandstorm" configure-acme-challenge cloudflare '{"token":"fixture-only"}'
if "$instance/sandstorm" configure-acme-challenge arbitrary '{}'; then exit 1; fi
if "$instance/sandstorm" configure-acme-challenge cloudflare '{}'; then exit 1; fi
test -s "$instance/var/mongo/passwd"
test ! -e "$instance/var/mongo/passwd.pending"
# The real FUSE mount requires host root. Run the same unprivileged database command
# against the live installation in a private mount namespace with its normal paths.
dev_package() {
  unshare --user --map-root-user --mount sh -eu -c '
    mount --make-rprivate /
    mount --bind "$1/var" "$1/latest/var"
    chroot "$1/latest" /bin/sandstorm-rust-shell --dev-package "$2" "$3" "$4" "$5" "$6"
  ' sh "$instance" "$mongo" "$1" "${2:-}" "${3:-}" "${4:-false}"
}
capnp encode "$project/src/sandstorm/package.capnp" Manifest <<<'(appVersion = 1)' > "$work/manifest"
dev_package insert dev-test app true < "$work/manifest"
if dev_package insert dev-test app true < "$work/manifest"; then exit 1; fi
dev_package update dev-test < "$work/manifest"
dev_package remove dev-test
if dev_package update dev-test < "$work/manifest"; then exit 1; fi
dev_package insert dev-test app false < "$work/manifest"
dev_package clear
if dev_package update dev-test < "$work/manifest"; then exit 1; fi
echo 'Verified development package insert, update, removal and startup cleanup without mongosh.'
cp "$instance/var/mongo/passwd" "$work/original"
"$instance/sandstorm" stop
mv "$instance/var/mongo/passwd" "$instance/var/mongo/passwd.pending"
start
cmp --silent "$work/original" "$instance/var/mongo/passwd"
test ! -e "$instance/var/mongo/passwd.pending"
"$instance/sandstorm" stop
ln "$instance/var/mongo/passwd" "$instance/var/mongo/passwd.pending"
start
test ! -e "$instance/var/mongo/passwd.pending"
cmp --silent "$work/original" "$instance/var/mongo/passwd"
check_https
cmp --silent "$work/original-keyfile" "$instance/var/mongo/keyfile"
echo 'Verified fresh Mongo setup, interrupted credential publication, and restart without node or mongosh.'

# Keep the active bundle through either kind of incomplete local update.
original_bundle=$(readlink "$instance/latest")
candidate="$work/sandstorm-999999"
mkdir -p "$candidate/bin" "$candidate/rust-shell/dist"
touch "$candidate/rust-shell/dist/"{index,standalone}.html
for missing in executable entrypoint; do
  if [[ $missing == entrypoint ]]; then
    touch "$candidate/bin/sandstorm-rust-shell"
    chmod +x "$candidate/bin/sandstorm-rust-shell"
    rm "$candidate/rust-shell/dist/index.html"
  fi
  tar -C "$work" -cJf "$work/incomplete.tar.xz" sandstorm-999999
  if "$instance/sandstorm" update "$work/incomplete.tar.xz" >"$work/update.log" 2>&1; then exit 1; fi
  grep -Fq 'Update lacks a required Rust shell component' "$work/update.log"
  test "$(readlink "$instance/latest")" = "$original_bundle"
done

echo "Verified incomplete update rejection."
[[ ${RUST_TEST_INTEROP:-} == 1 ]] || exit 0

# Switch mode at the same crash boundary. Secondary startup must use the
# staged password and serve authenticated requests against the existing DB.
"$instance/sandstorm" stop
mv "$instance/var/mongo/passwd" "$instance/var/mongo/passwd.pending"
for tool in node mongosh; do mv "$instance/latest/bin/$tool.disabled" "$instance/latest/bin/$tool"; done
mv "$work/meteor-programs" "$instance/latest/programs"
extra_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
sed -i 's/^RUST_SHELL_ONLY=yes$/RUST_SHELL_ONLY=no/' "$instance/sandstorm.conf"
echo "RUST_SHELL_PORT=$extra_port" >> "$instance/sandstorm.conf"
https=$extra_port
start
cmp --silent "$work/original" "$instance/var/mongo/passwd"
test ! -e "$instance/var/mongo/passwd.pending"
echo 'Verified incomplete update rejection and interrupted credential publication across mode switch.'
