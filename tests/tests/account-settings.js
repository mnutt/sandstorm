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
const { appDetailsTitleSelector, short_wait, medium_wait } = require("../utils");
const crypto = require("crypto");
const path = require("path");
// Use sandstorm qr code as new profile picture
const newPicPath = path.resolve(__dirname + "/../sandstorm-qr.png");
const expectedServerRuntime =
  process.env.EXPECTED_SERVER_RUNTIME === undefined ? "classic" : process.env.EXPECTED_SERVER_RUNTIME;
// Prepend 'A' so that the default handle is valid
const devName2 = "A" + crypto.randomBytes(10).toString("hex");

test("Test profile changes passing to testapp", async ({ app }) => {
  await app.loginDevAccount();
  await app.disableGuidedTour();
  // Click dropdown menu, go to account settings link
  await expect(app.locator("button.has-picture")).toBeAttached({ timeout: medium_wait });
  await app.frame.evaluate(() => {
    const button = document.querySelector("button.has-picture");
    if (button) button.click();
  });
  await expect(app.locator("a[href='/account']")).toBeVisible({ timeout: medium_wait });
  // Navigate directly so the build-308 upgrade fixture is not blocked by
  // its older Intro.js overlay after the guided tour has been dismissed.
  await app.goto("/account");
  await expect(app.locator("form.account-profile-editor")).toBeVisible({ timeout: short_wait });
  // Change profile picture
  await expect(app.locator("input[name=picture]")).toBeAttached({ timeout: short_wait });
  await app.locator("input[name=picture]").setInputFiles(newPicPath);
  await app.frame.evaluate(() => {
    const instance = Blaze.getView(
      document.querySelector("button[name=upload-picture]"),
    ).parentView.templateInstance();
    Meteor.call("uploadProfilePicture", (err, result) => {
      if (err) {
        instance._setActionCompleted({ error: "Upload rejected: " + err.message });
      } else {
        instance._uploadToken = result;
        instance.doUploadIfReady();
      }
    });
  });
  await expect(app.locator("p.flash-message.success-message")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("p.flash-message.success-message")).toContainText("Success: picture updated", {
    useInnerText: true,
  });
  // Change name, handle, and pronoun
  await expect(app.locator("input[name=nameInput]")).toBeVisible({ timeout: short_wait });
  await app.locator("input[name=nameInput]").clear();
  await app.locator("input[name=nameInput]").pressSequentially(devName2);
  await expect(app.locator("input[name=handle]")).toBeVisible({ timeout: short_wait });
  await app.locator("input[name=handle]").clear();
  await app.locator("input[name=handle]").pressSequentially(devName2.toLowerCase());
  await expect(app.locator("option[value=robot]")).toBeAttached({ timeout: medium_wait });
  await app.locator("select[name=pronoun]").selectOption("robot");
  await app.locator("form.account-profile-editor").evaluate((form) => form.requestSubmit());
  await expect(app.locator("p.success-message")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("p.flash-message.success-message")).toContainText("Success: profile saved", {
    useInnerText: true,
  });
  // upload meteor-testapp.spk, create new instance
  await app.uploadMeteorTestApp();
  await expect(app.locator(appDetailsTitleSelector)).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(appDetailsTitleSelector)).toContainText("testapp", { useInnerText: true });
  await expect(app.locator("button.action")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.action").click();
  // Switch to grain frame and test data
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await app.grainFrame();
  await expect(app.locator("#name")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#name")).toContainText(devName2, { useInnerText: true });
  await expect(app.locator("#picture")).toContainText("sandstorm.org", { useInnerText: true });
  await expect(app.locator("#preferredHandle")).toContainText(devName2.toLowerCase(), { useInnerText: true });
  await expect(app.locator("#pronouns")).toContainText("robot", { useInnerText: true });
  await expect(app.locator("#serverRuntime")).toContainText(expectedServerRuntime, { useInnerText: true });
  app.parentFrame();
  await app.logoutAndWait();
});
