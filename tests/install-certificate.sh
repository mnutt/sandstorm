#!/bin/bash
# Run as a non-root user: tests/install-certificate.sh sandstorm-0-fast.tar.xz
set -euo pipefail
bundle=$(realpath "${1:?expected a Sandstorm bundle}")
if [ "$EUID" = 0 ]; then
  echo "Run this test as an unprivileged user." >&2
  exit 1
fi

# Use the same executable path as the CI AppArmor profile for tests/run-local.sh.
if [ -n "${GITHUB_WORKSPACE:-}" ]; then
  work="$GITHUB_WORKSPACE/tests/tmp-sandstorm"
  mkdir -m 700 "$work"
else
  work=$(mktemp -d)
fi
cleanup() {
  if [ "$?" -ne 0 ] && [ -f "$work/var/log/sandstorm.log" ]; then
    tail -n 100 "$work/var/log/sandstorm.log" >&2
  fi
  if [ -x "$work/sandstorm" ]; then
    "$work/sandstorm" stop || return 1
  fi
  rm -rf "$work"
}
trap cleanup EXIT
cd "$work"
mkdir -p latest var/{log,pid,mongo} var/sandstorm/{apps,grains,downloads}
tar -xJf "$bundle" -C latest --strip-components=1
ln -s latest/sandstorm sandstorm
echo 7 > var/mongo/version
port=${SANDSTORM_TEST_HTTPS_PORT:-16443}
cat > sandstorm.conf <<CONF
BIND_IP=127.0.0.1
HTTPS_PORT=$port
PORT=$((port + 1))
MONGO_PORT=$((port + 2))
SMTP_LISTEN_PORT=$((port + 3))
BASE_URL=https://test.localhost:$port
WILDCARD_HOST=*.test.localhost:$port
UPDATE_CHANNEL=none
CONF

# Rotate from a self-signed RSA certificate to an ECDSA leaf signed by an intermediate.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=test.localhost \
  -addext 'subjectAltName=DNS:test.localhost,DNS:*.test.localhost' \
  -keyout first.key -out first.pem 2>/dev/null
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 \
  -subj /CN=root -addext basicConstraints=critical,CA:TRUE -keyout root.key -out root.pem
issue() {
  local name=$1 issuer=$2 subject=$3 extensions=$4
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -subj "/CN=$subject" -keyout "$name.key" |
    openssl x509 -req -days 1 -CA "$issuer.pem" -CAkey "$issuer.key" -CAcreateserial \
      -extfile <(echo "$extensions") -out "$name.pem"
}
issue intermediate root intermediate 'basicConstraints=critical,CA:TRUE'
issue second intermediate test.localhost 'subjectAltName=DNS:test.localhost,DNS:*.test.localhost'
cat second.pem intermediate.pem > fullchain.pem

check_certificate() {
  # Trust only the root for the second certificate. The server must supply the intermediate.
  timeout 5 openssl s_client -connect "127.0.0.1:$port" -servername grain.test.localhost \
    -verify_hostname grain.test.localhost -verify_return_error -CAfile "$1.pem" </dev/null >/dev/null
}

./sandstorm start
# The CLI socket may appear before the gateway has subscribed to TLS key changes.
for attempt in {1..60}; do
  if [ -S var/sandstorm/socket/shell-cli ]; then
    if timeout 90 ./sandstorm install-certificate first.key first.pem 2>error.log; then
      break
    fi
    if ! grep -q 'TLS gateway is not ready' error.log; then
      cat error.log >&2
      exit 1
    fi
  fi
  if [ "$attempt" = 60 ]; then
    echo "Timed out waiting for the TLS gateway" >&2
    exit 1
  fi
  sleep 1
done
check_certificate first
timeout 30 ./sandstorm install-certificate second.key fullchain.pem
check_certificate root

# A rejected update must leave both the live and persisted certificate intact.
expect_failure() {
  local message=$1
  shift
  if timeout 30 ./sandstorm install-certificate "$@" >error.log 2>&1; then
    echo "Unexpected success for $*" >&2
    exit 1
  fi
  grep -qF "$message" error.log || { cat error.log >&2; exit 1; }
}
openssl pkey -in first.key -aes256 -passout pass:test -out encrypted.key
# This passes the CLI's leaf/key check but must be rejected by the gateway.
cat first.pem > broken-chain.pem
printf '%s\n' '-----BEGIN CERTIFICATE-----' 'invalid' '-----END CERTIFICATE-----' >> broken-chain.pem
expect_failure "ERROR:" first.key broken-chain.pem
expect_failure "does not match" first.key fullchain.pem
expect_failure "PEM certificate chain" second.key /dev/null
expect_failure "Encrypted keys are unsupported" encrypted.key first.pem
expect_failure "Cannot read TLS files" missing.key first.pem
expect_failure "too many arguments" first.key first.pem extra
check_certificate root
./sandstorm stop
./sandstorm start
for attempt in {1..60}; do
  if check_certificate root 2>/dev/null; then exit 0; fi
  sleep 1
done
echo "Certificate did not survive restart" >&2
exit 1
