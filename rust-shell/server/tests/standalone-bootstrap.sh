#!/usr/bin/env bash
# Exercise a fresh installation, including the crash boundary after Mongo creates the first user.
set -euo pipefail
if (( EUID == 0 )); then echo "Run the disposable installer test as an unprivileged user." >&2; exit 1; fi
project=$(cd "$(dirname "$0")/../../.." && pwd)
bundle=$project/build/dev/packages/sandstorm-0-fast.tar.xz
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
OVERRIDE_SANDSTORM_DEFAULT_DIR="$instance" REPORT=no "$project/install.sh" -d -u "$bundle" >/dev/null
read -r http https mongo smtp < <(python3 - <<'PY'
import socket
sockets = [socket.socket() for _ in range(4)]
for s in sockets: s.bind(("127.0.0.1", 0))
print(*(s.getsockname()[1] for s in sockets))
PY
)
cat >> "$instance/sandstorm.conf" <<CONF
PORT=$http
HTTPS_PORT=$https
BASE_URL=https://local.sandstorm.io:$https
WILDCARD_HOST=*.local.sandstorm.io:$https
MONGO_PORT=$mongo
SMTP_LISTEN_PORT=$smtp
BIND_IP=127.0.0.1
UPDATE_CHANNEL=none
RUST_SHELL_ONLY=yes
CONF
for tool in node mongosh; do mv "$instance/latest/bin/$tool" "$instance/latest/bin/$tool.disabled"; done
start() {
  "$instance/sandstorm" start
  for ((i=0; i<240; i++)); do
    if curl -fsS --max-time 2 --unix-socket "$instance/var/sandstorm/socket/rust-shell-http" \
        -H "Host: local.sandstorm.io:$https" http://localhost/auth/options > "$work/options" 2>/dev/null; then
      python3 -c 'import json,sys; assert isinstance(json.load(sys.stdin), dict)' < "$work/options"
      return
    fi
    sleep .25
  done
  return 1
}
start
test -s "$instance/var/mongo/passwd"
test ! -e "$instance/var/mongo/passwd.pending"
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
echo 'Verified fresh Mongo setup, interrupted credential publication, and restart without node or mongosh.'
