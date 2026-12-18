#! /bin/bash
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
shopt -s extglob

SOURCE_ROOT=${SANDSTORM_SOURCE_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}
NATIVE_STAGE=${SANDSTORM_NATIVE_STAGE:-$SOURCE_ROOT}
SHELL_BUILD_DIR=${SANDSTORM_SHELL_BUILD_DIR:-$SOURCE_ROOT/shell-build}
BUNDLE_DIR=${SANDSTORM_BUNDLE_DIR:-$SOURCE_ROOT/bundle}
WORK_DIR=${SANDSTORM_WORK_DIR:-$SOURCE_ROOT/tmp}
NODE_MODULES_DIR=${SANDSTORM_NODE_MODULES_DIR:-$NATIVE_STAGE/node_modules}

mkdir -p "$WORK_DIR"
rm -rf "$BUNDLE_DIR"
: > "$WORK_DIR/host.list"

fail() {
  echo "make-bundle.sh: FAILED at line $1" >&2
  rm -rf "$BUNDLE_DIR"
  exit 1
}

trap 'fail ${LINENO}' ERR

copyDep() {
  # Copies a file from the system into the chroot.

  local FILE=$1
  local DST="$BUNDLE_DIR${FILE/#\/usr\/local/\/usr}"

  if [ -e "$DST" ]; then
    # already copied
    :
  elif [[ "$FILE" == /etc/* ]]; then
    # We'll want to copy configuration (e.g. for DNS) from the host at runtime.
    if [ -f "$FILE" ]; then
      echo "$FILE" >> "$WORK_DIR/host.list"
    fi
  elif [ -h "$FILE" ]; then
    # Symbolic link.
    # We copy over the target, and recreate the link.
    # Currently we denormalize the link because I'm not sure how to follow
    # one link at a time in bash (since readlink without -f gives a relative
    # path and I'm not sure how to interpret that against the link's path).
    # I'm sure there's a way, but whatever...
    mkdir -p $(dirname "$DST")
    local LINK=$(readlink -f "$FILE")
    ln -sf "${LINK/#\/usr\/local/\/usr}" "$DST"
    copyDep "$LINK"
  elif [ -d "$FILE" ]; then
    # Directory.  Make it, but don't copy contents; we'll do that later.
    mkdir -p "$DST"
  elif [ -f "$FILE" ]; then
    # Regular file.  Copy it over.
    mkdir -p $(dirname "$DST")
    cp "$FILE" "$DST"
  fi
}

copyDeps() {
  # Reads filenames on stdin and copies them into the chroot.

  while read FILE; do
    copyDep "$FILE"
  done
}

# Check for requiremnets.
for CMD in zip unzip xz gpg; do
  if ! which "$CMD" > /dev/null; then
    echo "Please install $CMD" >&2
    fail ${LINENO}
  fi
done

METEOR_DEV_BUNDLE=$("$SOURCE_ROOT/find-meteor-dev-bundle.sh")

# Start with the meteor bundle.
cp -r "$SHELL_BUILD_DIR/bundle" "$BUNDLE_DIR"
rm -f "$BUNDLE_DIR/README"
cp "$SOURCE_ROOT/meteor-bundle-main.js" "$BUNDLE_DIR/sandstorm-main.js"

# Meteor wants us to do `npm install` in the bundle to prepare it. Its generated server manifest
# pins build helpers that have since received security fixes, so update those pins before install.
# Native extensions must use Meteor's Node and build helpers rather than whatever is first on the
# host PATH.
(cd "$BUNDLE_DIR/programs/server" && \
 chmod u+w package.json npm-shrinkwrap.json && \
 PATH=$METEOR_DEV_BUNDLE/lib/node_modules/.bin:$METEOR_DEV_BUNDLE/bin:$PATH \
   "$METEOR_DEV_BUNDLE/bin/npm" pkg set \
     overrides.tar=8.0.5 \
     dependencies.underscore=1.13.8 \
     dependencies.node-gyp=12.4.0 \
     dependencies.@mapbox/node-pre-gyp=2.0.3 && \
 PATH=$METEOR_DEV_BUNDLE/lib/node_modules/.bin:$METEOR_DEV_BUNDLE/bin:$PATH \
   "$METEOR_DEV_BUNDLE/bin/npm" install --omit=dev --no-audit && \
 PATH=$METEOR_DEV_BUNDLE/lib/node_modules/.bin:$METEOR_DEV_BUNDLE/bin:$PATH \
   "$METEOR_DEV_BUNDLE/bin/npm" audit --omit=dev --audit-level=high)

# Ensure node-capnp is present where server startup looks first
# (process.cwd() starts at /programs/server in the runtime chroot).
mkdir -p "$BUNDLE_DIR/programs/server/node_modules"
cp "$NODE_MODULES_DIR/capnp.js" "$BUNDLE_DIR/programs/server/node_modules/capnp.js"
cp "$NODE_MODULES_DIR/capnp.node" "$BUNDLE_DIR/programs/server/node_modules/capnp.node"

# Copy over key binaries.
mkdir -p "$BUNDLE_DIR/bin"
cp "$NATIVE_STAGE/bin/sandstorm-http-bridge" "$BUNDLE_DIR/bin/sandstorm-http-bridge"
cp "$NATIVE_STAGE/bin/sandstorm" "$BUNDLE_DIR/sandstorm"
cp "$METEOR_DEV_BUNDLE/bin/node" "$BUNDLE_DIR/bin"

# The platform updater authenticates releases with the same OpenPGP key used by install.sh.
# Keep these outside of the chroot's include tree: they are runtime trust data for the updater.
mkdir -p "$BUNDLE_DIR/keys"
cp keys/release-keyring.gpg keys/release-key-fingerprint "$BUNDLE_DIR/keys"

# Keep the migration tools alongside the current database server.
cp "$SANDSTORM_MONGO_DIR"/{mongo,mongod,mongodump,mongod7,mongorestore7,mongosh} "$BUNDLE_DIR/bin"

cp $(which zip unzip xz gpg) "$BUNDLE_DIR/bin"

# 'node-fibers' depends on a package (detect-libc) that uses various heuristics
# to work out what libc implementation & version it was linked against. The more
# reliable ones use these commands, so we include them to increase the chances
# of success. Notably, without these detecting the correct libc fails if the
# bundle was built on current Archlinux (as of Jan. 2020).
cp $(which ldd getconf) "$BUNDLE_DIR/bin"

# Older installs might be symlinking /usr/local/bin/spk to
# /opt/sandstorm/latest/bin/spk, while newer installs link it to
# /opt/sandstorm/sandstorm. We should keep creating the old symlink to avoid
# breakages.
ln -s ../sandstorm "$BUNDLE_DIR/bin/spk"

# Binaries copied from Meteor aren't writable by default.
chmod u+w "$BUNDLE_DIR"/bin/*

# Copy over capnp schemas.
mkdir -p "$BUNDLE_DIR/usr/include"/{capnp,sandstorm}
cp "$SANDSTORM_CAPNP_SCHEMAS"/!(*test*).capnp "$BUNDLE_DIR/usr/include/capnp"
cp "$SOURCE_ROOT"/src/sandstorm/!(*-internal).capnp "$BUNDLE_DIR/usr/include/sandstorm"

# Copy over node_modules.
cp -r "$NODE_MODULES_DIR" "$BUNDLE_DIR/node_modules"

# Copy over all necessary shared libraries.
(ldd "$BUNDLE_DIR"/bin/* $(find "$BUNDLE_DIR" -name '*.node') || true) | \
  grep -o '[[:space:]]/[^ ]*' | copyDeps

# Determine dependencies needed to run getaddrinfo() and copy them over.  glibc loads the
# DNS library dynamically, so `ldd` alone won't tell us this.  Also we want to find out
# what config files are needed from /etc, though we don't copy them over until runtime.
cat > "$WORK_DIR/dnstest.c" << '__EOF__'
#include <sys/types.h>
#include <sys/socket.h>
#include <netdb.h>
#include <stdlib.h>

int main() {
  struct addrinfo* result;
  getaddrinfo("example.com", "http", NULL, &result);
  return 0;
}
__EOF__

$CC "$WORK_DIR/dnstest.c" -o "$WORK_DIR/dnstest"
strace "$WORK_DIR/dnstest" 2>&1 | grep -o '"/[^"]*"' | tr -d '"' | copyDeps

# Add some whitelisted entries to host.list that we always want to include,
# even if the build machine doesn't necessarily use them.  This helps handle
# systems that use resolvconf to manage /etc/resolv.conf.
# We skip copyDeps because it only adds files that exist on this system; we
# wish to make things work for systems configured differently from the build host.
cat >> "$WORK_DIR/host.list" << '__EOF__'
/etc/gai.conf
/etc/host.conf
/etc/hosts
/etc/nsswitch.conf
/etc/resolvconf
/etc/resolv.conf
/etc/services
/run/resolvconf
/run/systemd/resolve/resolv.conf
__EOF__

# Dedup the host.list and copy over.  Don't copy the ld.so.x files, though.
grep -v '/ld[.]so[.]' "$WORK_DIR/host.list" | sort | uniq > "$BUNDLE_DIR/host.list"

# Make mount points.
mkdir -p "$BUNDLE_DIR"/{dev,proc,tmp,etc,etc.host,run,run.host,var}
touch "$BUNDLE_DIR/dev"/{null,zero,random,urandom,fuse}

# Generate a suitable C.UTF-8 locale that we and Mongo can rely on
mkdir -p "$BUNDLE_DIR/usr/lib/locale"
localedef --no-archive --inputfile="$SOURCE_ROOT/localedata-C" --charmap=UTF-8 \
  "$BUNDLE_DIR/usr/lib/locale/C.UTF-8"

# Don't strip binaries.  Having symbols is very useful for debugging and profiling.  Debug symbols
# usually compress well, add basically no runtime perf impact when not being used by other tools,
# and the debug sections probably won't even get mapped until used let alone faulted in.

if [ -e "$SOURCE_ROOT/.git" ]; then
  git -C "$SOURCE_ROOT" rev-parse HEAD > "$BUNDLE_DIR/git-revision"
else
  echo "unknown" > "$BUNDLE_DIR/git-revision"
fi
echo "$USER@$HOSTNAME $(date)" > "$BUNDLE_DIR/buildstamp"

cat > "$BUNDLE_DIR/README.md" << '__EOF__'
# Sandstorm Bundle

See: http://sandstorm.org

This is a self-contained, batteries-included Sandstorm server. It should
work on any Linux kernel whose version is 3.13 or newer. The rest of your
filesystem is not touched and may as well be empty; everything will run in
a chroot.

This bundle is intended to be installed using the Sandstorm installer or
updater. To install Sandstorm, please run:

    curl https://install.sandstorm.org | bash

If you have already installed Sandstorm, you can update your installation to
this version by running:

    service sandstorm update <filename>.tar.xz
__EOF__
