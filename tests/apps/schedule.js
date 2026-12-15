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

const { test, expect } = require("../fixtures");
const { run_xfail, short_wait } = require("../utils");
// The tests in this file all follow a similar form, implemented by this function:
//
// 1. Schedule the job, by clicking on a given button in the test app.
// 2. Wait until the job is due to run (really, call runDueJobsAt()).
// 3. Check the debug log to verify that the job ran.
// 4. Wait some more.
// 5. Check if it ran again.
//
// The parameter is an object with properties:
//
// - app: the Sandstorm page
// - refStr: the refStr identifying which job type to schedule (hourly, oneshot...).
// - firstWaitDuration: how long the first wait should be (the second is always an
//   hour).
// - shouldRepeat: whether we should expect the task to run a second time. The test
//   passes only if the observed behavior agrees with this.
async function common({ app, refStr, firstWaitDuration, shouldRepeat }) {
  const selector = "#do-schedule-" + refStr;
  const now = Date.now();
  const firstCheck = now + firstWaitDuration;
  const secondCheck = firstCheck + 60 * 60 * 1000; // 1 hr
  await app.loginDevAccount();
  await app.uploadTestApp();
  await expect(app.locator("#grainTitle")).toContainText("Untitled Sandstorm Test App instance", {
    useInnerText: true,
  });
  await expect(app.locator("iframe.grain-frame")).toBeAttached({ timeout: short_wait });
  // Start opening this now, so we don't have to wait for it later when we
  // want to use it:
  const log = await app.openDebugLog();
  await app.grainFrame();
  await expect(app.locator(selector)).toBeAttached({ timeout: short_wait });
  await app.locator(selector).click();
  await expect(app.locator("#sched-response")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("#sched-response")).toContainText("Success: true", { useInnerText: true });
  app.parentFrame();
  await app.page.evaluate((time) => Meteor.call("runDueJobsAt", time), firstCheck);
  await expect(log.locator(".grainlog-contents > pre").first()).toBeVisible({ timeout: short_wait });
  await expect(log.locator(".grainlog-contents > pre")).toContainText("Running job " + refStr, {
    timeout: short_wait,
  });
  await app.page.evaluate((time) => Meteor.call("runDueJobsAt", time), secondCheck);
  const repeated = "Running job " + refStr + "\nRunning job " + refStr;
  const contents = log.locator(".grainlog-contents > pre");
  // Preserve the original expected-failure checks (#3295). Even the cancel
  // and one-shot cases first wait for a second entry, then require its absence.
  await expect.poll(() => contents.innerText(), { timeout: short_wait }).toContain(repeated);
  if (shouldRepeat) {
    await expect(contents).toContainText(repeated, { timeout: short_wait });
  } else {
    await expect(contents).not.toContainText(repeated);
  }
  await log.close();
}
if (run_xfail) {
  // https://github.com/sandstorm-io/sandstorm/issues/3295
  test("Test periodic tasks", async ({ app }) => {
    await common({
      app,
      refStr: "hourly",
      firstWaitDuration: 60 * 60 * 1000,
      shouldRepeat: true,
    });
  });
  test("Test canceling tasks", async ({ app }) => {
    await common({
      app,
      refStr: "hourly-cancel",
      firstWaitDuration: 60 * 60 * 1000,
      shouldRepeat: false,
    });
  });
  test("Test one-shot tasks", async ({ app }) => {
    await common({
      app,
      refStr: "oneshot",
      firstWaitDuration: 5 * 60 * 1000,
      shouldRepeat: false,
    });
  });
}
