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
const { callMeteorTestMethod, run_xfail, short_wait } = require("../utils");

test("Test title", async ({ app }) => {
  await app.goto("/");
  await expect(app.page).toHaveTitle("Sandstorm");
});

test("Test login command", async ({ app }) => {
  await app.loginDevAccount("TestingLogin");
  await expect(app.locator(".topbar .account>.show-popup")).toBeVisible({ timeout: short_wait });
  await expect(app.locator(".topbar .account>.show-popup")).toContainText("TestingLogin", {
    useInnerText: true,
  });
});

test("Test setup session clear invalidates token", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionSetupSessionClear");
});

test("Test OIDC signin URL and index migration coverage", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionOidcSigninAndIndexMigration");
});

test("Test replica migration coordination", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionReplicaMigrationCoordination");
});
if (run_xfail) {
  // https://github.com/sandstorm-io/sandstorm/issues/3615
  test("Test demo login command", async ({ app }) => {
    await app.loginDemo();
    await expect(app.locator(".topbar .account>.show-popup")).toBeVisible({ timeout: short_wait });
    await expect(app.locator(".topbar .account>.show-popup")).toContainText("Demo", { useInnerText: true });
  });
}
