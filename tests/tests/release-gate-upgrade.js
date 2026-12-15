// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

"use strict";

const { test, expect } = require("../fixtures");
const { medium_wait } = require("../utils");
const grainId = process.env.UPGRADE_GRAIN_ID;
const devName = process.env.UPGRADE_DEV_NAME;
const profileName = process.env.UPGRADE_PROFILE_NAME;
if (grainId && devName && profileName) {
  test("Existing build-308 grain survives the platform upgrade", async ({ app }) => {
    await app.loginDevAccount(devName);
    await app.disableGuidedTour();
    await app.goto("/grain/" + grainId);
    await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
    await app.grainFrame();
    await expect(app.locator("#name")).toBeVisible({ timeout: medium_wait });
    await expect(app.locator("#name")).toContainText(profileName, { useInnerText: true });
    await expect(app.locator("#serverRuntime")).toContainText("classic", { useInnerText: true });
    app.parentFrame();
    expect(app.page.url()).toContain("/grain/" + grainId);
  });
}
