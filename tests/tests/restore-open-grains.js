// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2016 Sandstorm Development Group, Inc. and contributors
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
const { appSelector, actionSelector, short_wait, medium_wait } = require("../utils");
const expectedHackerCMSGrainTitle = "Untitled Hacker CMS site";
const hackerCmsAppId = "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh";

test("Test restore open grains", async ({ app }) => {
  await app.loginDevAccount();
  // Create three Hacker CMS grains.
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  for (let i = 0; i < 2; i++) {
    await app.locator(".navitem-create-grain>a").click();
    await expect(app.locator(".app-list")).toBeVisible({ timeout: medium_wait });
    await app.locator(appSelector(hackerCmsAppId)).click();
    await expect(app.locator(actionSelector)).toBeVisible({ timeout: short_wait });
    await app.locator(actionSelector).click();
    await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
    await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, {
      useInnerText: true,
    });
  }
  const tabs = app.page.locator(".navbar-grains>li");
  const grainIds = await tabs.evaluateAll((items) => items.map((tab) => tab.getAttribute("data-grainid")));
  expect(grainIds).toHaveLength(3);
  await app.page.reload();
  const tab = (id) => app.locator(".navbar-grains>li[data-grainid='" + id + "']");
  for (const id of grainIds) await expect(tab(id)).toBeVisible({ timeout: medium_wait });
  await expect(tabs).toHaveCount(3);
  for (const id of grainIds) {
    await tab(id).locator("button.close-button").click();
    await expect(tab(id)).not.toBeAttached({ timeout: medium_wait });
  }
});
