#!/bin/sh
set -eu
umask 077
mkdir -p var/log var/pid var/sandstorm/apps var/sandstorm/grains var/sandstorm/downloads
if [ ! -d var/mongo ]; then
  mkdir var/mongo
  echo 7 > var/mongo/version
fi
cat > sandstorm.conf <<'CONFIG'
SERVER_USER=sandstorm
PORT=6080
MONGO_PORT=6081
BIND_IP=0.0.0.0
BASE_URL=http://sandstorm.localhost:16082
WILDCARD_HOST=*.sandstorm.localhost:16082
UPDATE_CHANNEL=none
CONFIG

./sandstorm start
trap './sandstorm stop; exit 0' TERM INT
tail --pid="$(cat var/pid/sandstorm.pid)" -n 20 -F var/log/sandstorm.log &
wait "$!"
# An unexpected daemon exit should be visible to the container runtime.
exit 1
