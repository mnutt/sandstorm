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
// Tests powerbox requests for `Identity` capabilities.
// The app's source code is hosted at https://github.com/sandstorm-io/sandstorm-test-python.
const crypto = require("crypto");
const APP_ID = "umeqc9yhncg63fjj6sahtw30nf99kfm6tgkuz8rmhn5dqtusnwah";

test("Test powerbox request contact", async ({ app }) => {
  // We need to prepend 'A' so that the default handle is always valid.
  const aliceName = "A" + crypto.randomBytes(10).toString("hex");
  const bobName = "A" + crypto.randomBytes(10).toString("hex");
  await app.loginDevAccount(aliceName);
  await app.installApp(
    "https://dl.sandstorm.org/testapps/sandstorm-test-python7.spk",
    "b06dc34b21ba3e8dcedc6d8bab351eac",
    APP_ID,
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  // First we need to make sure that Bob is in Alice's contacts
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
  await app.logoutAndWait();
  await app.loginDevAccount(bobName);
  await app.goto("/shared/" + result.result.token);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: short_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  const bobAccountId = await app.page.evaluate(() => Meteor.userId());
  const powerboxCardSelector =
    ".popup.request .candidate-cards .powerbox-card " +
    "button[data-card-id=frontendref-identity-" +
    bobAccountId +
    "]";
  await app.logoutAndWait();
  // OK, now create a new grain and share it to Bob through the powerbox.
  await app.loginDevAccount(aliceName);
  await app.disableGuidedTour();
  const grainId = await app.newGrain(APP_ID);
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await app.grainFrame();
  await expect(app.locator("#powerbox-request-identity")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-identity").click();
  app.parentFrame();
  await expect(app.locator(powerboxCardSelector)).toBeVisible({ timeout: short_wait });
  await app.locator(powerboxCardSelector).click();
  await expect(app.locator(".popup.request .selected-card>form button.connect-button")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".popup.request .selected-card>form button.connect-button").click();
  await app.grainFrame();
  await expect(app.locator("span.token")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-identity button")).toBeVisible({ timeout: short_wait });
  await app.locator("form.test-identity button").click();
  await expect(app.locator("form.test-identity div.result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-identity div.result")).toContainText(bobName, { useInnerText: true });
  // Now trash the grain as Bob.
  app.shell();
  await app.logoutAndWait();
  await app.loginDevAccount(bobName);
  await app.disableGuidedTour();
  await app.goto("/grain");
  await expect(app.locator(".grain-list-table .select-all-grains>input")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".grain-list-table .select-all-grains>input").click();
  await app.locator(".bulk-action-buttons button.move-to-trash").click();
  const trashResult = await app.frame.evaluate(
    ([grainId]) =>
      new Promise((done) => {
        // The bulk-action handler intentionally does not await callMeteor(). Send an
        // idempotent follow-up on the same DDP connection so this test does not move
        // on until the server has processed the UI-triggered trash operation.
        Meteor.call("moveGrainsToTrash", [grainId], function (error) {
          done({
            ok: !error,
            reason: error && (error.reason || error.message),
          });
        });
      }),
    [grainId],
  );
  expect(
    trashResult && trashResult.ok,
    "Bob's shared grain should be moved to trash before checking its capability; got: " +
      ((trashResult && trashResult.reason) || "unknown"),
  ).toEqual(true);
  // Now check that the grain can no longer restore the Identity capability.
  await app.logoutAndWait();
  await app.loginDevAccount(aliceName);
  await app.goto("/grain/" + grainId);
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await app.grainFrame();
  await expect(app.locator("span.token")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-identity button")).toBeVisible({ timeout: short_wait });
  // Revocation propagates asynchronously. Retry the same profile request until it fails.
  await expect(async () => {
    await app.locator("form.test-identity button").click();
    await expect(app.locator("form.test-identity div.result")).toContainText("failed to fetch profile", {
      timeout: 500,
    });
  }).toPass({ timeout: medium_wait });
});
