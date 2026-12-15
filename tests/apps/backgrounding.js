// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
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
// Here we are testing a toy app (see https://github.com/jparyani/sandstorm-test-app for the code).
// All it does is call stayAwake, and then either leak it's wakelock forever, or wait 15s and delete
// it. The first 2 tests below are the "leak forever" version, and the next 2 tests are for the
// "wait 15s" version.

"use strict";

const { expect, sequence } = require("../fixtures");
const { short_wait, medium_wait, long_wait } = require("../utils");

sequence((step) => {
  step("Install", async (app) => {
    await app.loginDevAccount();
    await app.installApp(
      "https://dl.sandstorm.org/testapps/background-test-0.spk",
      "dbed78d1ef5ed4a4f8193e829672623e",
      "duvq9t519fdcpetkk2s1axe1hdy91zc5svhzas2yfqpn8df9cd40",
    );
    await expect(app.locator("#grainTitle")).toContainText("Untitled SandstormTest", { useInnerText: true });
  });

  step("Test Notification", async (app) => {
    // We'll use the debugLog at the bottom of the test, but it's nice to open it early and give it time to load.
    const log = await app.openDebugLog();
    await expect(app.locator(".topbar .notifications .count")).toBeVisible({ timeout: short_wait });
    await expect(app.locator(".topbar .notifications .count")).toContainText("1", { useInnerText: true });
    await app.locator(".topbar .notifications>.show-popup").click();
    await expect(app.locator(".topbar .notifications .count")).not.toBeAttached({ timeout: short_wait });
    await app.locator(".notification-list .notification-item button").click();
    await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: medium_wait });
    await expect(log.locator(".grainlog-contents > pre")).toContainText("Grain has enabled backgrounding", {
      timeout: medium_wait,
    });
    await expect(log.locator(".grainlog-contents > pre")).toContainText(
      "Grain's backgrounding has been disabled",
      { timeout: medium_wait },
    );
    await log.close();
  });
});

sequence((step) => {
  step("Install Wakelock Dropper", async (app) => {
    await app.loginDevAccount();
    await app.installApp(
      "https://dl.sandstorm.org/testapps/background-test-drop-wakelock-1.spk",
      "963745fa41d602dfc7467cac2e1597b5",
      "duvq9t519fdcpetkk2s1axe1hdy91zc5svhzas2yfqpn8df9cd40",
    );
    await expect(app.locator("#grainTitle")).toContainText("Untitled SandstormTest", { useInnerText: true });
  });

  step("Test Notification Wakelock Dropper", async (app) => {
    // We'll use the debugLog at the bottom of the test, but it's nice to open it early and give it time to load.
    const log = await app.openDebugLog();
    await expect(app.locator(".topbar .notifications .count")).toBeVisible({ timeout: short_wait });
    await expect(app.locator(".topbar .notifications .count")).toContainText("1", { useInnerText: true });
    await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: medium_wait });
    await expect(log.locator(".grainlog-contents > pre")).toContainText("Grain has enabled backgrounding", {
      timeout: medium_wait,
    });
    await expect(log.locator(".grainlog-contents > pre")).toContainText(
      "Grain's backgrounding has been disabled",
      { timeout: long_wait },
    );
    await log.close();
  });
});
