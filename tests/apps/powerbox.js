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
// Here we are testing a toy app (see https://github.com/jparyani/sandstorm-test-app/tree/powerbox
// for the code). It has an "offer" and "request" button that lets us test the basics of the
// copy/paste powerbox flow.

"use strict";

const { test, expect } = require("../fixtures");
const { appSelector, actionSelector, short_wait, medium_wait } = require("../utils");
// Source at https://github.com/jparyani/sandstorm-test-app/tree/powerbox

test("Test Powerbox", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
    "f855d3c96e18e785a3a734a49919ef18",
    "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled PowerboxTest", { useInnerText: true });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#offer")).toBeVisible({ timeout: short_wait });
  await app.locator("#offer").click();
  await expect(app.locator("#offer-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#offer-result")).toContainText("offer: success", { useInnerText: true });
  app.parentFrame();
  await expect(app.locator("#powerbox-offer-url")).toBeVisible({ timeout: short_wait });
  const result = await app.locator("#powerbox-offer-url").innerText();
  await app.locator(".popup.offer .frame button.dismiss").click();
  await app.grainFrame();
  await app.locator("#request").click();
  app.parentFrame();
  await expect(app.locator("#powerbox-request-input")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-input").pressSequentially(result);
  await app.locator("#powerbox-request-form button").click();
  await app.grainFrame();
  await expect(app.locator("#request-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#request-result")).toContainText("request: footest", { useInnerText: true });
});

test("Test PowerboxSave", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
    "f855d3c96e18e785a3a734a49919ef18",
    "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled PowerboxTest", { useInnerText: true });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#offer")).toBeVisible({ timeout: short_wait });
  await app.locator("#offer").click();
  await expect(app.locator("#offer-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#offer-result")).toContainText("offer: success", { useInnerText: true });
  app.parentFrame();
  await expect(app.locator("#powerbox-offer-url")).toBeVisible({ timeout: short_wait });
  const result = await app.locator("#powerbox-offer-url").innerText();
  await app.locator(".popup.offer .frame button.dismiss").click();
  await app.grainFrame();
  await app.locator("#request-save-restore").click();
  app.parentFrame();
  await expect(app.locator("#powerbox-request-input")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-input").pressSequentially(result);
  await app.locator("#powerbox-request-form button").click();
  await app.grainFrame();
  await expect(app.locator("#request-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#request-result")).toContainText("request: footest", { useInnerText: true });
});
// This test adds `requiredPermissions` to the `restore` call that aren't satisfied.
// We test to make sure an error is thrown.

test("Test Powerbox with failing requirements", async ({ app }) => {
  await app.loginDevAccount();
  await app.installApp(
    "https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
    "f855d3c96e18e785a3a734a49919ef18",
    "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled PowerboxTest", { useInnerText: true });
  // We'll use the debugLog at the bottom of the test, but it's nice to open it early and give it time to load.
  const log = await app.openDebugLog();
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#offer")).toBeVisible({ timeout: short_wait });
  await app.locator("#offer").click();
  await expect(app.locator("#offer-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#offer-result")).toContainText("offer: success", { useInnerText: true });
  app.parentFrame();
  await expect(app.locator("#powerbox-offer-url")).toBeVisible({ timeout: short_wait });
  const result = await app.locator("#powerbox-offer-url").innerText();
  await app.locator(".popup.offer .frame button.dismiss").click();
  await app.grainFrame();
  await app.locator("#request-failing-requirements").click();
  app.shell();
  await expect(app.locator("#powerbox-request-input")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-input").pressSequentially(result);
  await app.locator("#powerbox-request-form button").click();
  await app.grainFrame();
  await expect(app.locator("#request-result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#request-result")).toContainText("request:", { useInnerText: true });
  await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: short_wait });
  await expect(log.locator(".grainlog-contents > pre").first()).toContainText(
    "Error: Capability revoked because a user involved in introducing it no longer has the necessary permissions",
    { useInnerText: true },
  );
});

test("Test Powerbox embedded request flow", async ({ app }) => {
  await app.loginDevAccount();
  await app.uploadTestApp();
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  const grainUrl = app.page.url();
  const grainId = grainUrl.split("/").pop();
  const cardSelector = '.powerbox-card button[data-card-id="grain-' + grainId + '"]';
  await app.goto("/apps");
  await expect(app.locator(appSelector("6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh"))).toBeVisible({
    timeout: short_wait,
  });
  await app.locator(appSelector("6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh")).click();
  await expect(app.locator(actionSelector)).toBeVisible({ timeout: short_wait });
  await app.locator(actionSelector).click();
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  await app.grainFrame();
  await expect(app.locator("#do-powerbox-request")).toBeAttached({ timeout: medium_wait });
  await app.locator("#do-powerbox-request").click();
  app.parentFrame();
  await expect(app.locator(cardSelector)).toBeVisible({ timeout: medium_wait });
  await app.locator(cardSelector).click();
  await expect(app.locator(".powerbox-iframe-mount iframe")).toBeVisible({ timeout: short_wait });
  await app.enterFrame(".powerbox-iframe-mount iframe");
  await expect(app.locator("#cap-text")).toBeVisible({ timeout: medium_wait });
  await app.locator("#cap-text").pressSequentially("foo bar baz");
  await app.locator("#do-fulfill").click();
  app.parentFrame();
  await app.grainFrame();
  await expect(app.locator("#result-text")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#result-text")).toContainText("foo bar baz", { useInnerText: true });
});

test("Test Powerbox query", async ({ app }) => {
  await app.loginDevAccount();
  // Install another app that we can match against. This can be any app other than
  // test-app.spk -- I'm only using the old test app here because it's probably already
  // downloaded.
  await app.installApp(
    "https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
    "f855d3c96e18e785a3a734a49919ef18",
    "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth",
  );
  const otherGrainUrl = app.page.url();
  const otherGrainId = otherGrainUrl.split("/").pop();
  await app.uploadTestApp();
  const grainUrl = app.page.url();
  const grainId = grainUrl.split("/").pop();
  async function tryQuery(buttonId, expectedMatches) {
    await app.grainFrame(grainId);
    await expect(app.locator(buttonId)).toBeAttached({ timeout: medium_wait });
    await app.locator(buttonId).click();
    app.shell();
    await expect(app.locator(".popup ul.candidate-cards")).toBeVisible({ timeout: short_wait });
    for (const id in expectedMatches) {
      const cardSelector = '.powerbox-card button[data-card-id="grain-' + id + '"]';
      if (expectedMatches[id]) {
        await expect(app.locator(cardSelector)).toBeAttached();
      } else {
        await expect(app.locator(cardSelector)).not.toBeAttached();
      }
    }
    await app.locator("button.close-popup").click();
  }
  await tryQuery("#do-powerbox-request", { [grainId]: true, [otherGrainId]: false });
  await tryQuery("#do-powerbox-request-no-match", { [grainId]: false, [otherGrainId]: false });
  await tryQuery("#do-powerbox-request-wildcard", { [grainId]: true, [otherGrainId]: false });
  // multi-descriptor adds a UiView descriptor into the mix, so our grain of another app
  // will be returned.
  await tryQuery("#do-powerbox-request-multi-descriptor", { [grainId]: true, [otherGrainId]: true });
});
