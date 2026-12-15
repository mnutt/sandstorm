// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2020 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

"use strict";

const { test, expect } = require("../fixtures");
const { medium_wait } = require("../utils");

test("Test system api", async ({ app }) => {
  const selector = "#do-test-system-api";
  await app.loginDevAccount();
  await app.uploadTestApp();
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  // Start opening this now, so we don't have to wait for it later when we
  // want to use it:
  const log = await app.openDebugLog();
  await app.grainFrame();
  await expect(app.locator(selector)).toBeAttached({ timeout: medium_wait });
  await app.locator(selector).click();
  await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: medium_wait });
  await expect(log.locator(".grainlog-contents > pre").first()).toContainText("testSystemApi() passed.", {
    useInnerText: true,
  });
  // Close the grain log, and switch back to to the main window, to avoid
  // confusing future tests:
  await log.close();
});
