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
const { appSelector, short_wait, long_wait } = require("../utils");

test("Test autoupdates", async ({ app }) => {
  const appId = "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh";
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    appId,
    true,
  );
  await app.disableGuidedTour();
  await app.locator(appSelector(appId)).click();
  await app.frame.evaluate(() => {
    Meteor.call("fetchAppIndexTest");
  });
  await expect(app.locator(".topbar .notifications .count")).toBeVisible({ timeout: long_wait });
  await expect(app.locator(".topbar .notifications .count")).toContainText("1", { useInnerText: true });
  await expect(app.locator(".package-info > .version > .content")).toContainText("<unknown>", {
    useInnerText: true,
  });
  await app.locator(".topbar .notifications>.show-popup").click();
  await expect(app.locator(".app-updates")).toBeVisible({ timeout: short_wait });
  await app.locator(".notification-list .notification-item button[type=submit]").click();
  await expect(app.locator(".app-updates")).not.toBeAttached({ timeout: short_wait });
  await app.goto("/");
  await app.goto("/apps/" + appId);
  await expect(app.locator(".package-info > .version > .content")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".package-info > .version > .content")).toContainText("2015-06-29", {
    useInnerText: true,
  });
});
