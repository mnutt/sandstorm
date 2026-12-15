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

const { test, expect, acceptDialog } = require("../fixtures");
const { short_wait, medium_wait } = require("../utils");
const crypto = require("crypto");
const expectedHackerCMSGrainTitle = "Untitled Hacker CMS site";
const hackerCmsAppId = "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh";

test("Test grain trash", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  const firstUserName = await app.page.evaluate(() => Meteor.user().profile.name);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  const grainUrl = app.page.url();
  const grainId = grainUrl.split("/").pop();
  const grainCheckboxSelector = ".grain-list td.select-grain input[data-grainid='" + grainId + "']";
  const grainTabLinkSelector = ".navbar-grains>li[data-grainid='" + grainId + "']>a";
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await expect(app.locator(".topbar .share > .show-popup")).toBeVisible({ timeout: short_wait });
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  const tokenResponse = await app.locator("#share-token-text").innerText();
  const secondUserName = await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.goto(tokenResponse);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: short_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  await expect(app.locator(".navitem-open-grain>a")).toBeVisible({ timeout: short_wait });
  await app.locator(".navitem-open-grain>a").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: medium_wait });
  await app.locator(grainCheckboxSelector).click();
  await app.locator(".bulk-action-buttons button.move-to-trash").click();
  await app.locator("button.show-trash").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: short_wait });
  await app.locator("button.show-main-list").click();
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
  await app.locator(grainTabLinkSelector).click();
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial>p")).toContainText("This grain is in your trash.", {
    useInnerText: true,
  });
  await app.locator("button.restore-from-trash").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  await app.loginDevAccount(firstUserName);
  await app.disableGuidedTour();
  await app.goto(grainUrl);
  await expect(app.locator(".navitem-open-grain>a")).toBeVisible({ timeout: short_wait });
  await app.locator(".navitem-open-grain>a").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: medium_wait });
  await app.locator(grainCheckboxSelector).click();
  await app.locator(".bulk-action-buttons button.move-to-trash").click();
  await app.locator("button.show-trash").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: short_wait });
  await app.locator("button.show-main-list").click();
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
  await app.locator(grainTabLinkSelector).click();
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial>p")).toContainText("This grain is in your trash.", {
    useInnerText: true,
  });
  await app.loginDevAccount(secondUserName);
  await app.disableGuidedTour();
  await app.goto(grainUrl);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial>p")).toContainText(
    "You can no longer access this grain because its owner has moved it to the trash.",
    { useInnerText: true },
  );
  await app.locator(".navitem-open-grain>a").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: short_wait });
  await app.locator(grainCheckboxSelector).click();
  await app.locator(".bulk-action-buttons button.move-to-trash").click();
  await app.locator("button.show-trash").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: medium_wait });
  await app.locator(grainCheckboxSelector).click();
  await app.locator(".bulk-action-buttons button.remove-permanently").click();
  await app.locator("button.show-main-list").click();
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
  await app.locator("button.show-trash").click();
  await expect(app.locator("button.show-main-list")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
  await app.loginDevAccount(firstUserName);
  await app.disableGuidedTour();
  await expect(app.locator(".navitem-open-grain>a")).toBeVisible({ timeout: short_wait });
  await app.locator(".navitem-open-grain>a").click();
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.show-trash").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: medium_wait });
  await app.locator(grainCheckboxSelector).click();
  await app.locator(".bulk-action-buttons button.remove-permanently").click();
  await app.locator("button.show-main-list").click();
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
  await app.locator("button.show-trash").click();
  await expect(app.locator("button.show-main-list")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(grainCheckboxSelector)).not.toBeAttached();
});

test("Test topbar trash button", async ({ app }) => {
  // We need to prepend 'A' so that the default handle is always valid.
  const devName1 = "A" + crypto.randomBytes(10).toString("hex");
  const devName2 = "A" + crypto.randomBytes(10).toString("hex");
  await app.loginDevAccount(devName2);
  const devAccountId2 = await app.page.evaluate(() => Meteor.userId());
  await app.logoutAndWait();
  await app.loginDevAccount(devName1);
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const grainUrl = app.page.url();
  const grainId = grainUrl.split("/").pop();
  const grainCheckboxSelector = ".grain-list td.select-grain input[data-grainid='" + grainId + "']";
  const firstShare = await app.frame.evaluate(
    ([grainId, devAccountId2]) =>
      new Promise((done) => {
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainId,
          "petname",
          { allAccess: null },
          { user: { accountId: devAccountId2, title: "title 1" } },
          function (error, result) {
            done({ error: error, result: result });
          },
        );
      }),
    [grainId, devAccountId2],
  );
  expect(!firstShare.error).toEqual(true);
  await app.logoutAndWait();
  await app.loginDevAccount(devName2);
  await app.goto("/shared/" + firstShare.result.token);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#deleteGrain")).toBeVisible({ timeout: medium_wait });
  await acceptDialog(app.page, () => app.locator("#deleteGrain").click());
  await expect(app.locator("button.show-trash")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.show-trash").click();
  await expect(app.locator(grainCheckboxSelector)).toBeVisible({ timeout: medium_wait });
  await app.goto(grainUrl);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial>p")).toContainText("This grain is in your trash.", {
    useInnerText: true,
  });
  await expect(app.locator("#deleteGrain")).not.toBeAttached();
  await app.logoutAndWait();
  await app.loginDevAccount(devName1);
  const secondShare = await app.frame.evaluate(
    ([grainId, devAccountId2]) =>
      new Promise((done) => {
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainId,
          "petname",
          { allAccess: null },
          { user: { accountId: devAccountId2, title: "title 2" } },
          function (error, result) {
            done({ error: error, result: result });
          },
        );
      }),
    [grainId, devAccountId2],
  );
  expect(!secondShare.error).toEqual(true);
  await app.logoutAndWait();
  await app.loginDevAccount(devName2);
  await app.goto("/shared/" + secondShare.result.token);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#deleteGrain")).toBeVisible({ timeout: short_wait });
});
