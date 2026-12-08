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

THIS_DIR=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")

cd "$THIS_DIR"

export SANDSTORM_DIR="${SANDSTORM_DIR:-/opt/sandstorm}"

test -e assets/ssjekyll5.spk || curl https://dl.sandstorm.org/testapps/ssjekyll5.spk > assets/ssjekyll5.spk
test -e assets/ssjekyll6.spk || curl https://dl.sandstorm.org/testapps/ssjekyll6.spk > assets/ssjekyll6.spk
test -e assets/ssjekyll7.spk || curl https://dl.sandstorm.org/testapps/ssjekyll7.spk > assets/ssjekyll7.spk

NIGHTWATCH_PARAMS=()

chrome_version=158.0.8127.107

resolve_browser_binary() {
  local product=$1 candidate binary reported_version
  shift
  for candidate in "$@"; do
    [[ -n "$candidate" ]] || continue
    binary=$(type -P -- "$candidate") || continue
    reported_version=$("$binary" --version 2>/dev/null) || continue
    if [[ " $reported_version " == *" $chrome_version "* ]]; then
      printf '%s\n' "$binary"
      return
    fi
  done

  ./node_modules/.bin/browsers install "$product@$chrome_version" \
    --path "$THIS_DIR/.browsers" --format '{{path}}'
}

if [ ! -z "${TESTCASE:-}" ]; then
  # This is awkward because the test case name usually has spaces, but we need
  # to pass it as a single argument on the command-line. So, we concoct a bash
  # array with TESTNAME containing the name, spacing and all.
  read TESTFILE TESTNAME <<< "$TESTCASE"
  if [ -z "$TESTNAME" ]; then
    NIGHTWATCH_PARAMS=(-t $TESTFILE)
  else
    NIGHTWATCH_PARAMS=(-t $TESTFILE --testcase "$TESTNAME")
  fi
  SKIP_UNITTESTS=true
fi

NIGHTWATCH_CHROME_BINARY=$(resolve_browser_binary chrome "${NIGHTWATCH_CHROME_BINARY:-}" \
  chrome google-chrome google-chrome-stable chromium chromium-browser)
NIGHTWATCH_CHROMEDRIVER_BINARY=$(resolve_browser_binary chromedriver \
  "${NIGHTWATCH_CHROMEDRIVER_BINARY:-}" chromedriver)
export NIGHTWATCH_CHROME_BINARY NIGHTWATCH_CHROMEDRIVER_BINARY

if [[ -z "${LAUNCH_URL:-}" ]]; then
  if [[ -z "${SKIP_UNITTESTS:-}" ]]; then
    ../shell/test-packages.sh -f
    nightwatch -e unittests "${NIGHTWATCH_PARAMS[@]}"
  fi
  nightwatch -e default "${NIGHTWATCH_PARAMS[@]}"
else
  sed "s|.*launch_url.*|\"launch_url\" : \"$LAUNCH_URL\",|g" nightwatch.json > nightwatch.tmp.json
  if [[ -z "${SKIP_UNITTESTS:-}" ]]; then
    ../shell/test-packages.sh -f
    nightwatch -e unittests -c ./nightwatch.tmp.json "${NIGHTWATCH_PARAMS[@]}"
  fi
  nightwatch -e default -c ./nightwatch.tmp.json "${NIGHTWATCH_PARAMS[@]}"
fi
