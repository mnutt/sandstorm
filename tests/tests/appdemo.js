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

"use strict";

const { test, expect } = require("../fixtures");
const { short_wait, medium_wait } = require("../utils");

test("Test appdemo link", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
    true,
  );
  await app.logoutAndWait();
  await app.goto("/");
  await app.goto("/appdemo/nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh");
  await expect(app.locator(".demo-startup-modal .start")).toBeVisible({ timeout: medium_wait });
  // Dismiss introjs overlay if present
  await app.frame.evaluate(() => {
    const overlay = document.querySelector(".introjs-overlay");
    if (overlay) overlay.parentNode.removeChild(overlay);
    const tooltip = document.querySelector(".introjs-helperLayer");
    if (tooltip) tooltip.parentNode.removeChild(tooltip);
  });
  await expect(app.locator(".demo-startup-modal .start")).toContainText("Hacker CMS", { useInnerText: true });
  await app.locator(".demo-startup-modal .start").click();
  await expect(app.locator("iframe.grain-frame")).toBeAttached({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
});
