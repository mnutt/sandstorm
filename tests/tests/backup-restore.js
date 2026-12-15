// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2015 Sandstorm Development Group, Inc. and contributors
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
const JSZip = require("jszip");
const fs = require("fs");

test("Test backup and restore", async ({ app }) => {
  const randomValue = "" + Math.random();
  await app.loginDevAccount();
  // sandstorm-test-python, v0
  await app.installApp(
    "https://dl.sandstorm.org/testapps/test-0.spk",
    "9111a8c70938276d28a00468a18a25c7",
    "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#randomId")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#randomId")).toContainText("initial state", { useInnerText: true });
  await app.locator("#state").fill(randomValue);
  await app.locator("#state").press("Enter");
  await expect(app.locator("#randomId")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#randomId")).toContainText(randomValue, { useInnerText: true });
  app.shell();
  const [download] = await Promise.all([
    app.page.waitForEvent("download", { timeout: 5000 }),
    app.clickTopbarButton("#backupGrain"),
  ]);
  expect(download.suggestedFilename()).toMatch(/\.zip$/);
  const downloadPath = test.info().outputPath(download.suggestedFilename());
  await download.saveAs(downloadPath);
  const zip = await JSZip.loadAsync(fs.readFileSync(downloadPath));
  expect(zip.file("metadata")).toBeTruthy();
  const state = zip.file("data/state");
  expect(state).toBeTruthy();
  expect(await state.async("string")).toBe(randomValue);
  await app.locator("li.navitem-grain.current button.close-button").click();
  await app.goto("/grain");
  await expect(app.locator("button.restore-button")).toBeVisible({ timeout: short_wait });
  await app.locator("button.restore-button input[type=file]").setInputFiles(downloadPath);
  await app.frame.evaluate(() => {
    // This function is run in the browser context.
    const input = document.querySelector("button.restore-button input[type=file]");
    const file = input.files[0];
    restoreBackup(file);
  });
  await expect(app.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#randomId")).toBeAttached({ timeout: medium_wait });
  await expect(app.locator("#randomId")).toContainText(randomValue, { useInnerText: true });
  app.shell();
});
