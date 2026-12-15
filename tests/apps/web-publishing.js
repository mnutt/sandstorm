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
// Here we are testing a toy app (see https://github.com/jparyani/sandstorm-test-app/tree/web-
// publishing for the code). It publishes a simple file to /var/www with a single span of id=result.
// It also has a "shutdown" button, that when clicked, changes the static published site to have the
// text "Shutdown success" and then exits.

"use strict";

const { test, expect } = require("../fixtures");
const { short_wait } = require("../utils");
// Source at https://github.com/jparyani/sandstorm-test-app/tree/web-publishing

test("Basic web publishing", async ({ app }) => {
  await app.loginDevAccount();
  await app.uploadTestApp();
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#public-address")).toBeVisible({ timeout: short_wait });
  const result = await app.locator("#public-address").innerText();
  await app.goto(result);
  await expect(app.locator("#result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#result")).toContainText("Success", { useInnerText: true });
});
// Source at https://github.com/jparyani/sandstorm-test-app/tree/web-publishing

test("Web publishing with grain shutdown", async ({ app }) => {
  // Disable browser caching to ensure we get fresh content after shutdown
  await (
    await app.page.context().newCDPSession(app.page)
  ).send("Network.setCacheDisabled", { cacheDisabled: true });
  await app.loginDevAccount();
  await app.uploadTestApp();
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#public-address")).toBeVisible({ timeout: short_wait });
  const result = await app.locator("#public-address").innerText();
  const publicAddress = result;
  // Wait for and click the shutdown button
  await expect(app.locator("#shutdown")).toBeVisible({ timeout: short_wait });
  await app.locator("#shutdown").click();
  // Wait for the navigation to /shutdown to complete (button disappears as page changes)
  await expect(app.locator("#shutdown")).not.toBeAttached({ timeout: short_wait });
  app.parentFrame();
  await app.goto(publicAddress);
  await expect(app.locator("#result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#result")).toContainText("Shutdown success", { useInnerText: true });
});
