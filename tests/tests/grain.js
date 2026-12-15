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

const { test, expect, sequence, acceptDialog } = require("../fixtures");
const {
  appDetailsTitleSelector,
  actionSelector,
  run_xfail,
  short_wait,
  medium_wait,
  long_wait,
  very_long_wait,
} = require("../utils");
const path = require("path");
const assetsPath = path.resolve(__dirname, "../assets");
const expectedHackerCMSButtonText = "Create new site";
const expectedHackerCMSGrainTitle = "Untitled Hacker CMS site";
const expectedGitWebGrainTitle = "Untitled GitWeb repository";
for (const demo of run_xfail ? [true, false] : [false]) {
  const prefix = demo ? "Demo: " : "Dev Account- ";
  sequence((step) => {
    step(prefix + "Test local install", async (app) => {
      if (demo) await app.loginDemo();
      else await app.loginDevAccount();
      await app.goto("/upload-test");
      await expect(app.locator("#upload-app")).toBeVisible({ timeout: short_wait });
      const upload = () => app.locator("#upload-app").setInputFiles(path.join(assetsPath, "ssjekyll6.spk"));
      if (demo) {
        expect(await acceptDialog(app.page, upload)).toBe("Unauthorized [403]");
      } else {
        await upload();
        await expect(app.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
        await app.locator("#confirmInstall").click();
        await app.disableGuidedTour();
        await expect(app.locator(actionSelector)).toBeVisible({ timeout: short_wait });
        await expect(app.locator(actionSelector)).toContainText(expectedHackerCMSButtonText, {
          useInnerText: true,
        });
        // Create a grain so that we see the newer version / older version indicators after
        // upgrade / downgrade.
        await app.locator(actionSelector).click();
        await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
      }
    });
    step(prefix + "Test upgrade", async (app) => {
      await app.goto("/upload-test");
      await expect(app.locator("#upload-app")).toBeVisible({ timeout: short_wait });
      const upload = () => app.locator("#upload-app").setInputFiles(path.join(assetsPath, "ssjekyll7.spk"));
      if (demo) {
        expect(await acceptDialog(app.page, upload)).toBe("Unauthorized [403]");
      } else {
        await upload();
        await expect(app.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
        await app.locator("#confirmInstall").click();
        await app.disableGuidedTour();
        await expect(app.locator(".app-details .older-version")).toBeVisible({ timeout: short_wait });
        await app.locator(".app-details .older-version .upgradeGrains").click();
        await expect(app.locator(".app-details .older-version")).not.toBeAttached({ timeout: short_wait });
      }
    });
    step(prefix + "Test downgrade", async (app) => {
      await app.goto("/upload-test");
      await expect(app.locator("#upload-app")).toBeVisible({ timeout: short_wait });
      const upload = () => app.locator("#upload-app").setInputFiles(path.join(assetsPath, "ssjekyll5.spk"));
      if (demo) {
        expect(await acceptDialog(app.page, upload)).toBe("Unauthorized [403]");
      } else {
        await upload();
        await expect(app.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
        await app.locator("#confirmInstall").click();
        await app.disableGuidedTour();
        await expect(app.locator(".app-details .newer-version")).toBeVisible({ timeout: short_wait });
      }
    });
    step(prefix + "Test remote install", async (app) => {
      await app.goto(
        app.baseURL +
          "/install/ca690ad886bf920026f8b876c19539c1?url=https://dl.sandstorm.org/testapps/ssjekyll8.spk",
      );
      await app.disableGuidedTour();
      await expect(app.locator("#step-confirm")).toBeVisible({ timeout: very_long_wait });
      await app.locator("#confirmInstall").click();
      await expect(app.locator(appDetailsTitleSelector)).toBeVisible({ timeout: short_wait });
      await expect(app.locator(appDetailsTitleSelector)).toContainText("Hacker CMS", { useInnerText: true });
    });
    step(prefix + "Test new grain", async (app) => {
      await expect(app.locator(actionSelector)).toBeVisible({ timeout: short_wait });
      await app.locator(actionSelector).click();
      await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
      await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, {
        useInnerText: true,
      });
    });
    step(prefix + "Test grain frame", async (app) => {
      await app.grainFrame();
      await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
      await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
      app.parentFrame();
    });
    step(prefix + "Test grain restart", async (app) => {
      await app.locator("#restartGrain").click();
      await app.grainFrame();
      await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
      await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
      app.parentFrame();
    });
    step(prefix + "Test grain debug", async (app) => {
      const log = await app.openDebugLog();
      await expect(log.locator(".grainlog-title").first()).toBeVisible({ timeout: medium_wait });
      await expect(log.locator(".grainlog-title").first()).toContainText(
        "Debug log: " + expectedHackerCMSGrainTitle,
        { useInnerText: true },
      );
      await log.close();
    });
  });
}

test("Test grain not found", async ({ app }) => {
  await app.goto("/grain/BogusGrainId");
  await expect(app.locator(".grain-not-found")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".grain-not-found")).toContainText("No grain found", { useInnerText: true });
  await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.goto("/grain/BogusGrainId");
  await expect(app.locator(".grain-not-found")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".grain-not-found")).toContainText("No grain found", { useInnerText: true });
});

test("Test clone grain title", async ({ app }) => {
  const originalTitle = "Untitled Test App test page";
  const copyTitle = "Copy of " + originalTitle;
  await app.loginDevAccount();
  // sandstorm-test-python, v0
  await app.installApp(
    "https://dl.sandstorm.org/testapps/test-0.spk",
    "9111a8c70938276d28a00468a18a25c7",
    "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh",
  );
  await expect(app.locator("#grainTitle")).toContainText(originalTitle, { useInnerText: true });
  await app.clickTopbarButton("#cloneGrain");
  await expect(app.locator("#grainTitle")).toContainText(copyTitle, { timeout: medium_wait });
});

test("Sign in at grain URL", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const devName = await app.page.evaluate(() => Meteor.user().profile.name);
  const grainUrl = app.page.url();
  await app.logoutAndWait();
  await app.goto("/");
  await app.goto(grainUrl);
  await expect(app.locator(".request-access")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".request-access")).toContainText("Please sign in to request access.", {
    useInnerText: true,
  });
  await app.frame.evaluate(
    ([name]) => {
      window.loginDevAccount(name);
    },
    [devName],
  );
  await expect(app.locator("iframe.grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Now try it with a /shared/ path.
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  const response = await app.locator("#share-token-text").innerText();
  await app.logoutAndWait();
  const otherName = await app.loginDevAccount();
  // Generate a new user.
  await app.logoutAndWait();
  await app.goto("/");
  await app.goto(response);
  await expect(app.locator("iframe.grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.frame.evaluate(
    ([name]) => {
      window.loginDevAccount(name);
    },
    [otherName],
  );
  // It's unclear whether there should be an incognito prompt here.
  // See https://github.com/sandstorm-io/sandstorm/issues/1076
  // .waitForElementVisible("button.reveal-identity-button", medium_wait)
  // .click("button.reveal-identity-button")
  await expect(app.locator(".request-access")).not.toBeAttached({ timeout: medium_wait });
  // The forget grain button only appears once we've logged in.
  await expect(app.locator("#deleteGrain")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("iframe.grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Log out then log in again while visiting the grain URL. Since the token has
  // already been redeemed, this may exercise a different code path than is
  // exercised above.
  await app.logoutAndWait();
  await app.goto("/");
  await app.goto(response);
  await expect(app.locator("iframe.grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.frame.evaluate(
    ([name]) => {
      window.loginDevAccount(name);
    },
    [otherName],
  );
  await expect(app.locator(".request-access")).not.toBeAttached({ timeout: medium_wait });
  // The forget grain button only appears once we've logged in.
  await expect(app.locator("#deleteGrain")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("iframe.grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
});

test("Logging out closes grain", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.logoutAndWait();
  await expect(app.locator(".request-access")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".request-access")).toContainText("Please sign in to request access.", {
    useInnerText: true,
  });
  // At one point, we erroneously displayed two copies of the message. Check that there's only one.
  const response = await app.frame.evaluate(() => {
    return document.querySelectorAll(".request-access").length;
  });
  expect(response).toEqual(1);
});

test("Test grain anonymous user", async ({ app }) => {
  // Upload app as normal user
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
  );
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  // Navigate to the url with an anonymous user
  const response = await app.locator("#share-token-text").innerText();
  await app.logoutAndWait();
  await app.goto(response);
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await expect(app.locator(".popup.login button.dismiss")).toBeVisible({ timeout: short_wait });
  await app.locator(".popup.login button.dismiss").click();
  // "Stay anonymous"
  await expect(app.locator(".popup.login")).not.toBeAttached({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
});
// Test roleless sharing between multiple users

test("Test roleless sharing", async ({ app }) => {
  // Upload app as 1st user
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
  );
  const firstUserName = await app.page.evaluate(() => Meteor.user().profile.name);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  // Navigate to the url with 2nd user
  const response = await app.locator("#share-token-text").innerText();
  await app.loginDevAccount();
  await app.disableGuidedTour();
  const secondUserName = await app.page.evaluate(() => Meteor.user().profile.name);
  await app.goto(response);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  // Navigate to the re-shared url with 3rd user
  const resharedLink = await app.locator("#share-token-text").innerText();
  await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.goto(resharedLink);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  await app.loginDevAccount(firstUserName);
  await app.disableGuidedTour();
  await app.goto(resharedLink);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.locator(".topbar .share > .show-popup").click();
  await app.locator(".popup.share .who-has-access").click();
  await expect(app.locator(".popup.who-has-access")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".popup.who-has-access .people td")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator(".popup.who-has-access .people td")).toContainText(secondUserName, {
    useInnerText: true,
  });
});
// Test sharing between multiple users. The users here are different from those in the
// "Test roleless sharing" case to ensure that the incognito interstitial always appears.

test("Test role sharing", async ({ app }) => {
  // Upload app as 1st user
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/gitweb5.spk",
    "26eb486a44085512a678c543fc7c1fdd",
    "6va4cjamc21j0znf5h5rrgnv0rpyvh1vaxurkrgknefvj0x63ash",
  );
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedGitWebGrainTitle, { useInnerText: true });
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator("#shareable-link-tab .share-token-role")).toBeVisible({ timeout: medium_wait });
  await expect
    .poll(() => app.locator("#shareable-link-tab .share-token-role").inputValue())
    .toContain("can read and write");
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  // Navigate to the url with 2nd user
  const response = await app.locator("#share-token-text").innerText();
  await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.goto(response);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedGitWebGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#offer-iframe")).toBeAttached({ timeout: medium_wait });
  // Wait for GitWeb's offer iframe.
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator("#shareable-link-tab .share-token-role")).toBeVisible({ timeout: medium_wait });
  await expect
    .poll(() => app.locator("#shareable-link-tab .share-token-role").inputValue())
    .toContain("can read and write");
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  // Navigate to the re-shared url with 3rd user
  const resharedLink = await app.locator("#share-token-text").innerText();
  await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.goto(resharedLink);
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedGitWebGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#offer-iframe")).toBeAttached({ timeout: medium_wait });
  // Wait for GitWeb's offer iframe.
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator("#shareable-link-tab .share-token-role")).toBeVisible({ timeout: medium_wait });
  await expect
    .poll(() => app.locator("#shareable-link-tab .share-token-role").inputValue())
    .toContain("can read and write");
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
});

test("Test grain reveal identity interstitial", async ({ app }) => {
  // Upload app as normal user
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/ssjekyll8.spk",
    "ca690ad886bf920026f8b876c19539c1",
    "nqmcqs9spcdpmqyuxemf0tsgwn8awfvswc58wgk375g4u25xv6yh",
  );
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  const shareLink = await app.locator("#share-token-text").innerText();
  await app.goto(shareLink);
  // Reveal identity option should not come up on visiting our own link.
  await app.goto(shareLink);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Navigate to the url as a different user
  await app.loginDevAccount();
  await app.disableGuidedTour();
  // Try incognito
  await app.goto(shareLink);
  await expect(app.locator(".incognito-button")).toBeVisible({ timeout: short_wait });
  await app.locator(".incognito-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const response = await app.frame.evaluate(() => {
    return globalGrains.getActive().isIncognito();
  });
  expect(response).toEqual(true);
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  // Try redeeming as current user
  // TODO(someday): pick a better app that shows off the different userid/username
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("a.open-non-anonymously")).toBeVisible({ timeout: short_wait });
  await app.locator("a.open-non-anonymously").click();
  await expect(app.locator("button.reveal-identity-button")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.reveal-identity-button").click();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  // Reveal identity option should not come up on reloading the page.
  await app.goto(shareLink);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  const incognitoAfterReload = await app.frame.evaluate(() => {
    return globalGrains.getActive().isIncognito();
  });
  expect(incognitoAfterReload).toEqual(false);
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
  await app.locator(".topbar .share > .show-popup").click();
  await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
  await app.locator("#shareable-link-tab-header").click();
  await expect(app.locator(".new-share-token")).toBeVisible({ timeout: short_wait });
  await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
  await expect(app.locator("#share-token-text")).toBeVisible({ timeout: medium_wait });
  const newShareLink = await app.locator("#share-token-text").innerText();
  await app.goto(newShareLink);
  // Reveal identity option should not come up on visiting our own link.
  await app.goto(newShareLink);
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText(expectedHackerCMSGrainTitle, { useInnerText: true });
  await app.grainFrame();
  await expect(app.locator("#publish")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#publish")).toContainText("Publish", { useInnerText: true });
  app.shell();
});
