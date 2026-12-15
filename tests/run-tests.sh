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

PLAYWRIGHT_CHROME_BINARY=$(resolve_browser_binary chrome "${PLAYWRIGHT_CHROME_BINARY:-}" \
  chrome google-chrome google-chrome-stable chromium chromium-browser)
export PLAYWRIGHT_CHROME_BINARY

if [[ -n "${TESTCASE:-}" ]]; then
  read -r file name <<< "$TESTCASE"
  export SANDSTORM_TEST_NAME="$name"
  exec playwright test --no-deps "/${file%.js}\.js$"
fi

if [[ -z "${SKIP_UNITTESTS:-}" ]]; then
  ../shell/test-packages.sh -f
fi

# Run sequentially to isolate server changes, even when the first phase fails.
# Separate output directories keep the second run from deleting failure traces.
status=0
PLAYWRIGHT_JUNIT_OUTPUT_FILE=reports/server.xml \
  playwright test --project=server --output=reports/server || status=$?
playwright test --project=browser --no-deps || status=$?
exit "$status"
