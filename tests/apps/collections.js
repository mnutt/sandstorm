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
const COLLECTIONS_APP_ID = "s3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h";
const COLLECTIONS_PACKAGE_ID = "e9408a7c077f7a9baeb9c02f0437ae40";
const COLLECTIONS_PACKAGE_URL = "https://dl.sandstorm.org/testapps/collections3.spk";
async function setGrainTitle(app, collectionTitle) {
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: short_wait });
  await acceptDialog(app.page, () => app.locator("#grainTitle").click(), collectionTitle);
  await app.grainFrame();
  await expect(app.locator("button[title='add description']")).toBeVisible({ timeout: short_wait });
  await app.locator("button[title='add description']").click();
  await expect(app.locator("form.description-row>input[type=text]")).toBeVisible({ timeout: short_wait });
  await app.locator("form.description-row>input[type=text]").pressSequentially("This is " + collectionTitle);
  await app.locator("form.description-row>button.primary-button").click();
  await expect(app.locator(".description-row p")).toContainText("This is " + collectionTitle);
  app.shell();
}
function powerboxCardSelector(grainId) {
  return ".popup.request .candidate-cards .powerbox-card button[data-card-id=grain-" + grainId + "]";
}

test("Test Collections", async ({ app }) => {
  // Prepend 'A' so that the default handle is valid.
  const devNameAlice = "A" + crypto.randomBytes(10).toString("hex");
  const devNameBob = "A" + crypto.randomBytes(10).toString("hex");
  const devNameCarol = "A" + crypto.randomBytes(10).toString("hex");
  await app.loginDevAccount(devNameBob);
  const bobAccountId = await app.page.evaluate(() => Meteor.userId());
  await app.logoutAndWait();
  await app.loginDevAccount(devNameCarol);
  const carolAccountId = await app.page.evaluate(() => Meteor.userId());
  await app.logoutAndWait();
  await app.loginDevAccount(devNameAlice);
  await app.installApp(COLLECTIONS_PACKAGE_URL, COLLECTIONS_PACKAGE_ID, COLLECTIONS_APP_ID);
  await setGrainTitle(app, "Collection A");
  const shareToBob = await app.frame.evaluate(
    ([bobAccountId]) =>
      new Promise((done) => {
        // Share Collection A to Bob.
        const grainId = Grains.findOne()._id;
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainId,
          "petname",
          { allAccess: null },
          { user: { accountId: bobAccountId, title: "Collection A" } },
          function (error) {
            done({ error: error, grainId: grainId });
          },
        );
      }),
    [bobAccountId],
  );
  const grainIdA = shareToBob.grainId;
  expect(!shareToBob.error).toEqual(true);
  const grainIdB = await app.newGrain(COLLECTIONS_APP_ID);
  await setGrainTitle(app, "Collection B");
  const grainIdC = await app.newGrain(COLLECTIONS_APP_ID);
  await setGrainTitle(app, "Collection C");
  await app.goto("/grain/" + grainIdA);
  await app.grainFrame();
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: medium_wait,
  });
  await app.locator("table.grain-list-table>tbody>tr.add-grain>td>button").click();
  app.shell();
  await expect(app.locator(powerboxCardSelector(grainIdB))).toBeVisible({ timeout: short_wait });
  await app.locator(powerboxCardSelector(grainIdB)).click();
  // Add with 'editor' permissions.
  await expect(app.locator(".popup.request .selected-card>form input[value='0']")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".popup.request .selected-card>form input[value='0']").click();
  await app.locator(".popup.request .selected-card>form button.connect-button").click();
  await app.grainFrame();
  // Wait for B to be listed before adding C so the two insertions cannot race.
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain td>button")).toContainText(
    "Collection B",
    { useInnerText: true },
  );
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator("table.grain-list-table>tbody>tr.add-grain>td>button").click();
  app.shell();
  await expect(app.locator(powerboxCardSelector(grainIdC))).toBeVisible({ timeout: short_wait });
  await app.locator(powerboxCardSelector(grainIdC)).click();
  // Add with 'viewer' permissions.
  await expect(app.locator(".popup.request .selected-card>form input[value='1']")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".popup.request .selected-card>form input[value='1']").click();
  await app.locator(".popup.request .selected-card>form button.connect-button").click();
  await app.grainFrame();
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(3).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(3).grain td>button")).toContainText(
    "Collection C",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(3).grain .td-app-icon.click-to-go").click();
  app.shell();
  await app.grainFrame(grainIdC);
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection C", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  app.shell();
  await app.logoutAndWait();
  // Log in as Bob
  await app.loginDevAccount(devNameBob);
  await app.goto("/grain/" + grainIdA);
  await app.grainFrame();
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection A", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain td>button")).toContainText(
    "Collection B",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(2).grain .td-app-icon.click-to-go").click();
  app.shell();
  await app.grainFrame(grainIdB);
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection B", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  // As Bob, add collection A to collection B, creating a cycle of references.
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator("table.grain-list-table>tbody>tr.add-grain>td>button").click();
  app.shell();
  await expect(app.locator(powerboxCardSelector(grainIdA))).toBeVisible({ timeout: short_wait });
  await app.locator(powerboxCardSelector(grainIdA)).click();
  // Add with 'viewer' permissions.
  await expect(app.locator(".popup.request .selected-card>form input[value='1']")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".popup.request .selected-card>form input[value='1']").click();
  await app.locator(".popup.request .selected-card>form button.connect-button").click();
  // Navigate back to collection A by clicking on it in collection B.
  await app.grainFrame();
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator("table.grain-list-table>tbody tr:nth-child(2).grain .td-app-icon.click-to-go").click();
  app.shell();
  await app.grainFrame(grainIdA);
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(3).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(3).grain td>button")).toContainText(
    "Collection C",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(3).grain .td-app-icon.click-to-go").click();
  app.shell();
  await app.grainFrame(grainIdC);
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection C", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).not.toBeAttached();
  app.shell();
  const shareToCarol = await app.frame.evaluate(
    ([carolAccountId, grainIdB]) =>
      new Promise((done) => {
        // As Bob, share Collection B to Carol.
        Meteor.call(
          "newApiToken",
          { accountId: Meteor.userId() },
          grainIdB,
          "petname",
          { allAccess: null },
          { user: { accountId: carolAccountId, title: "Collection B" } },
          function (error) {
            done({ error: error });
          },
        );
      }),
    [carolAccountId, grainIdB],
  );
  expect(!shareToCarol.error).toEqual(true);
  await app.logoutAndWait();
  // Log in as Carol
  await app.loginDevAccount(devNameCarol);
  await app.goto("/grain/" + grainIdB);
  await app.grainFrame();
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection B", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain td>button")).toContainText(
    "Collection A",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(2).grain .td-app-icon.click-to-go").click();
  await app.grainFrame(grainIdA);
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection A", {
    useInnerText: true,
  });
  // Carol does not have edit permissions.
  await expect(app.locator(".description-row button.description-button")).not.toBeAttached();
  app.shell();
  await app.logoutAndWait();
  // Log back in as Alice
  await app.loginDevAccount(devNameAlice);
  await app.goto("/grain/" + grainIdA);
  await app.disableGuidedTour();
  await app.grainFrame();
  // Unlink collection B from collection A.
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(3).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(2).grain td>button")).toContainText(
    "Collection B",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(2).grain td>input[type=checkbox]").click();
  await expect(app.locator(".bulk-action-buttons>button[title='unlink selected grains']")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".bulk-action-buttons>button[title='unlink selected grains']").click();
  app.shell();
  await app.logoutAndWait();
  // Log back in as Carol. Check that she can no longer access collection A.
  await app.loginDevAccount(devNameCarol);
  // Add some characters onto the end of the URL because otherwise we trigger
  // the grain-tab restore logic and tabs open for both Collection A and Collection B.
  await app.goto("/grain/" + grainIdA + "/#");
  await expect(app.locator(".grain-interstitial.request-access")).toBeVisible({ timeout: medium_wait });
});

test("Test collections anonymous user", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(COLLECTIONS_PACKAGE_URL, COLLECTIONS_PACKAGE_ID, COLLECTIONS_APP_ID);
  await setGrainTitle(app, "Collection A");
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
            done({ error: error, grainId: grainId, token: (result || {}).token });
          },
        );
      }),
  );
  const grainIdA = result.grainId;
  const tokenA = result.token;
  expect(!result.error).toEqual(true);
  const grainIdB = await app.newGrain(COLLECTIONS_APP_ID);
  await setGrainTitle(app, "Collection B");
  await app.goto("/grain/" + grainIdA);
  await app.grainFrame();
  await expect(app.locator("table.grain-list-table>tbody>tr.add-grain>td>button")).toBeVisible({
    timeout: medium_wait,
  });
  await app.locator("table.grain-list-table>tbody>tr.add-grain>td>button").click();
  app.shell();
  await expect(app.locator(powerboxCardSelector(grainIdB))).toBeVisible({ timeout: short_wait });
  await app.locator(powerboxCardSelector(grainIdB)).click();
  // Add with 'editor' permissions.
  await expect(app.locator(".popup.request .selected-card>form input[value='0']")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".popup.request .selected-card>form input[value='0']").click();
  await app.locator(".popup.request .selected-card>form button.connect-button").click();
  await expect(app.locator(".popup.request")).not.toBeAttached({ timeout: medium_wait });
  // Visit token A anonymously. The link should still work.
  app.shell();
  await app.frame.evaluate(
    () =>
      new Promise((done) => {
        Meteor.logout(function () {
          done();
        });
      }),
  );
  await app.goto("/shared/" + tokenA);
  await expect(app.locator(".popup.login button.close-popup")).toBeVisible({ timeout: short_wait });
  await app.locator(".popup.login button.close-popup").click();
  await app.grainFrame();
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection A", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(1).grain")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator("table.grain-list-table>tbody tr:nth-child(1).grain td>button")).toContainText(
    "Collection B",
    { useInnerText: true },
  );
  await app.locator("table.grain-list-table>tbody tr:nth-child(1).grain .td-app-icon.click-to-go").click();
  app.shell();
  await app.grainFrame(grainIdB);
  await expect(app.locator(".description-row p")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".description-row p")).toContainText("This is Collection B", {
    useInnerText: true,
  });
  await expect(app.locator(".description-row button.description-button")).toBeVisible({
    timeout: short_wait,
  });
  app.shell();
  const sharedUrlGrainB = app.page.url();
  await app.loginDevAccount();
  await app.goto(sharedUrlGrainB);
  await expect(app.locator(".grain-interstitial button.reveal-identity-button")).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(".grain-interstitial button.reveal-identity-button").click();
  await app.grainFrame(grainIdB);
});
