// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2020 Sandstorm Development Group, Inc. and contributors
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
const { medium_wait } = require("../utils");
async function callMeteor(app, method, args) {
  const result = await app.frame.evaluate(
    ([method, args]) =>
      new Promise((done) => {
        const meteor = window.Package.meteor.Meteor;
        meteor.call(method, ...args, function (error) {
          done(error ? { error: error.message } : { ok: true });
        });
      }),
    [method, args],
  );
  expect(result, method + " completed successfully").toEqual({ ok: true });
}

test("Test saving and restoring capabilities via AppHooks", async ({ app }) => {
  const objectId = "apphooks-persistent-callback";
  await app.loginDevAccount();
  await app.disableGuidedTour();
  await app.uploadMeteorTestApp();
  await expect(app.locator("button.action")).toBeVisible({ timeout: medium_wait });
  await app.locator("button.action").click();
  await app.grainFrame();
  // This response proves the fixture's DDP connection is ready.
  await expect(app.locator("#serverRuntime")).toBeVisible({ timeout: medium_wait });
  await expect(app.locator("#serverRuntime")).toContainText(
    "serverRuntime: " +
      (process.env.EXPECTED_SERVER_RUNTIME === undefined ? "classic" : process.env.EXPECTED_SERVER_RUNTIME),
    { useInnerText: true },
  );
  await callMeteor(app, "schedule", [objectId]);
  app.shell();
  const grainUrl = app.page.url();
  const grainId = new URL(grainUrl).pathname.split("/")[2];
  // Remove the grain iframe before shutdown so DDP cannot restart it.
  await app.locator(".navbar-grains>li[data-grainid='" + grainId + "']>button.close-button").click();
  await expect(app.locator("#grain-frame-" + grainId)).not.toBeAttached({ timeout: medium_wait });
  await app.goto("/apps");
  await expect(app.locator(".upload-button")).toBeVisible({ timeout: medium_wait });
  await callMeteor(app, "shutdownGrain", [grainId]);
  await callMeteor(app, "runDueJobsAt", [Date.now() + 2 * 60 * 60 * 1000]);
  await app.goto(grainUrl);
  await expect(app.locator("#openDebugLog")).toBeVisible({ timeout: medium_wait });
  const log = await app.openDebugLog();
  await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: medium_wait });
  const orderedEvents = new RegExp(
    "saving: " + objectId + ".*restoring: " + objectId + ".*Running callback: " + objectId,
    "s",
  );
  await expect(
    log.locator(".grainlog-contents > pre"),
    "Callback was saved, restored after shutdown, and run through AppHooks",
  ).toHaveText(orderedEvents, { timeout: medium_wait });
  await log.close();
});
