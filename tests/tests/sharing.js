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
const { short_wait, medium_wait } = require("../utils");
const crypto = require("crypto");
const expectedHackerCMSGrainTitle = "Untitled Hacker CMS site";
const hackerCmsAppId = "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh";

test("Test open direct share link", async ({ app }) => {
  // The first dev user will be automatically created with the call to installApp().
  // We need to prepend 'A' so that the default handle is always valid.
  const devName2 = "A" + crypto.randomBytes(10).toString("hex");
  await app.loginDevAccount(devName2);
  const devAccountId2 = await app.page.evaluate(() => Meteor.userId());
  await app.logoutAndWait();
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const share = await app.frame.evaluate(
    ([data]) =>
      new Promise((done) => {
        const grainId = Grains.findOne()._id;
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainId,
          "petname",
          { allAccess: null },
          { user: { accountId: data, title: "user2 title" } },
          function (error, result) {
            Meteor.logout();
            done({ error: error, result: result });
          },
        );
      }),
    [devAccountId2],
  );
  expect(!share.error).toEqual(true);
  // First, try visiting the link while already logged in.
  await app.loginDevAccount(devName2);
  await app.goto("/shared/" + share.result.token);
  await expect(app.locator("iframe.grain-frame")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText("user2 title", { useInnerText: true });
  expect(app.page.url().startsWith(app.baseURL + "/grain/")).toBe(true);
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Next, try visiting the link while not logged in.
  await app.logoutAndWait();
  await app.goto("/shared/" + share.result.token);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial")).toContainText("This link was intended for the user:", {
    useInnerText: true,
  });
  await app.locator(".grain-interstitial button.sign-in").click();
  await expect(app.locator("iframe.grain-frame")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText("user2 title", { useInnerText: true });
  expect(app.page.url().startsWith(app.baseURL + "/grain/")).toBe(true);
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Now try while logged in as a third user.
  await app.logoutAndWait();
  await app.loginDevAccount();
  await app.goto("/shared/" + share.result.token);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".grain-interstitial")).toContainText("This link was intended for the user:", {
    useInnerText: true,
  });
  await app.locator(".grain-interstitial button.sign-in").click();
  await expect(app.locator("iframe.grain-frame")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText("user2 title", { useInnerText: true });
  expect(app.page.url().startsWith(app.baseURL + "/grain/")).toBe(true);
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
});

test("Test revoked share link", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const result = await app.frame.evaluate(
    () =>
      new Promise((done) => {
        const grainId = Grains.findOne()._id;
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainId,
          "petname",
          { allAccess: null },
          { webkey: { forSharing: true } },
          function (error, result) {
            done({ error: error, result: result });
          },
        );
      }),
  );
  expect(!result.error).toEqual(true);
  const error = await app.frame.evaluate(
    ([tokenId]) =>
      new Promise((done) => {
        Meteor.call("updateApiToken", tokenId, { revoked: true }, function (error) {
          Meteor.logout(function (logoutErr) {
            done({ updateError: error, logoutError: logoutErr });
          });
        });
      }),
    [result.result.id],
  );
  expect(!error.updateError).toEqual(true);
  expect(!error.logoutError).toEqual(true);
  await app.goto("/shared/" + result.result.token);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".grain-interstitial")).toContainText("Sorry, this link has been revoked", {
    useInnerText: true,
  });
  await app.loginDevAccount();
  await app.goto("/shared/" + result.result.token);
  await expect(app.locator(".grain-interstitial")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".grain-interstitial")).toContainText("Sorry, this link has been revoked", {
    useInnerText: true,
  });
});

test("Test share popup no permission", async ({ app }) => {
  const sharePopupSelector = ".topbar .share > .show-popup";
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    hackerCmsAppId,
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await expect(app.locator(sharePopupSelector)).toBeVisible({ timeout: medium_wait });
  const grainUrl = app.page.url();
  await app.logoutAndWait();
  await app.goto("/");
  await app.goto(grainUrl);
  await expect(app.locator(".grain-interstitial.request-access")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(sharePopupSelector)).not.toBeAttached();
  await app.loginDevAccount();
  await app.goto(grainUrl);
  await expect(app.locator(".grain-interstitial.request-access")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(sharePopupSelector)).not.toBeAttached();
});
// TODO(cleanup): Move other sharing tests into this file.
