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
const { callMeteorTestMethod, run_xfail, short_wait, medium_wait } = require("../utils");
const crypto = require("crypto");
if (run_xfail) {
  // https://github.com/sandstorm-io/sandstorm/issues/3239
  test("Test link credentials", async ({ app }) => {
    // Prepend 'A' so that the default handle is valid.
    const devName1 = "A" + crypto.randomBytes(10).toString("hex");
    const devName2 = "A" + crypto.randomBytes(10).toString("hex");
    const devName3 = "A" + crypto.randomBytes(10).toString("hex");
    const devCredentialId1 = crypto
      .createHash("sha256")
      .update("dev:" + devName1)
      .digest("hex");
    const devCredentialId3 = crypto
      .createHash("sha256")
      .update("dev:" + devName3)
      .digest("hex");
    await app.goto("/");
    // Upgrade a demo account to a real account by linking an credential.
    await app.goto("/demo");
    await app.disableGuidedTour();
    await expect(app.locator(".demo-startup-modal .start")).toBeVisible({ timeout: medium_wait });
    await app.locator(".demo-startup-modal .start").click();
    await app.disableGuidedTour();
    await expect(app.locator(".main-content>.app-list")).toBeAttached({ timeout: medium_wait });
    await app.locator(".login>button.show-popup").click();
    await expect(app.locator(".login-buttons-list")).toBeVisible({ timeout: short_wait });
    await app.locator(".login-buttons-list button.dev").click();
    await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
    await app.locator("input[name=name]").pressSequentially(devName1);
    await app.locator(".login-buttons-list form.dev button[type=submit]").click();
    await expect(app.locator("form.account-profile-editor")).toBeVisible({ timeout: short_wait });
    // confirm profile
    // Profile defaulted to new credential's name, not "Demo User".
    await expect
      .poll(() => app.locator("form.account-profile-editor input[name=nameInput]").inputValue())
      .toContain(devName1);
    await app.locator("form.account-profile-editor").evaluate((form) => form.requestSubmit());
    const response = await app.frame.evaluate(() => {
      return Meteor.user().profile.identicon;
    });
    // The identicon ID is based on the credential ID.
    expect(response).toEqual(devCredentialId1);
    await app.logoutAndWait();
    // Linking the first credential to a new account should fail.
    await app.loginDevAccount(devName2);
    await app.goto("/account");
    await expect(app.locator("button.link-new-credential")).toBeVisible({ timeout: short_wait });
    await app.locator("button.link-new-credential").click();
    await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
    await app.locator(".login-buttons-list button.dev").click();
    await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
    await app.locator("input[name=name]").pressSequentially(devName1);
    await app.locator(".login-buttons-list form.dev button[type=submit]").click();
    await expect(app.locator(".flash-message.error-message")).toBeAttached({ timeout: medium_wait });
    await expect(app.locator(".flash-message.error-message")).toContainText("Error linking credential", {
      useInnerText: true,
    });
    // Linking a third credential to the second account should succeed.
    await app.locator("button.link-new-credential").click();
    await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
    await app.locator(".login-buttons-list button.dev").click();
    await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
    await app.locator("input[name=name]").pressSequentially(devName3);
    await app.locator(".login-buttons-list form.dev button[type=submit]").click();
    await expect(
      app.locator(".credentials-tabs li[data-credential-id='" + devCredentialId3 + "']"),
    ).toBeVisible({ timeout: medium_wait });
    await app.locator(".credentials-tabs li[data-credential-id='" + devCredentialId3 + "']").click();
    await expect(
      app.locator("input.toggle-login[data-credential-id='" + devCredentialId3 + "']"),
    ).toBeAttached({ timeout: short_wait });
    await expect(
      app.locator("input.toggle-login[data-credential-id='" + devCredentialId3 + "']:checked"),
    ).toBeAttached();
    // Set the credential to non-login.
    await app.locator("input.toggle-login[data-credential-id='" + devCredentialId3 + "']").click();
    await expect(
      app.locator("input.toggle-login[data-credential-id='" + devCredentialId3 + "']:checked"),
    ).not.toBeAttached({ timeout: short_wait });
    await app.logoutAndWait();
    // Linking the third credential to the original account should succeed.
    //
    // If we try `loginDevAccount(devName1)`, we get stuck on waiting for the applist to appear,
    // because our original user is a demo user without a signup key.
    await app.frame.evaluate(
      ([name]) => {
        window.loginDevAccount(name);
      },
      [devName1],
    );
    await expect(app.locator(".account>button.show-popup")).toBeVisible({ timeout: medium_wait });
    await app.goto("/account");
    await expect(app.locator("button.link-new-credential")).toBeVisible({ timeout: short_wait });
    await app.locator("button.link-new-credential").click();
    await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
    await app.locator(".login-buttons-list button.dev").click();
    await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
    await app.locator("input[name=name]").pressSequentially(devName3);
    await app.locator(".login-buttons-list form.dev button[type=submit]").click();
    await expect(
      app.locator(".credentials-tabs li[data-credential-id='" + devCredentialId3 + "']"),
    ).toBeVisible({ timeout: medium_wait });
    await app.locator(".credentials-tabs li[data-credential-id='" + devCredentialId3 + "']").click();
    // Because it is shared with another account, the credential does not have the ability to login.
    await expect(
      app.locator("input.toggle-login[data-credential-id='" + devCredentialId3 + "']:checked"),
    ).not.toBeAttached();
  });
}

test("Test try login with non-login credential", async ({ app }) => {
  const otherCredentialName = crypto.randomBytes(10).toString("hex");
  const otherCredentialId = crypto
    .createHash("sha256")
    .update("dev:" + otherCredentialName)
    .digest("hex");
  await app.loginDevAccount();
  await app.goto("/account");
  await expect(app.locator("button.link-new-credential")).toBeVisible({ timeout: short_wait });
  await app.locator("button.link-new-credential").click();
  await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
  await app.locator(".login-buttons-list button.dev").click();
  await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
  await app.locator("input[name=name]").pressSequentially(otherCredentialName);
  await app.locator(".login-buttons-list form.dev button[type=submit]").click();
  await expect(
    app.locator(".credentials-tabs li[data-credential-id='" + otherCredentialId + "']"),
  ).toBeVisible({ timeout: medium_wait });
  await app.locator(".credentials-tabs li[data-credential-id='" + otherCredentialId + "']").click();
  await expect(
    app.locator("input.toggle-login[data-credential-id='" + otherCredentialId + "']"),
  ).toBeAttached({ timeout: short_wait });
  await expect(
    app.locator("input.toggle-login[data-credential-id='" + otherCredentialId + "']:checked"),
  ).toBeAttached();
  await app.locator("input.toggle-login[data-credential-id='" + otherCredentialId + "']").click();
  await expect(
    app.locator("input.toggle-login[data-credential-id='" + otherCredentialId + "']:checked"),
  ).not.toBeAttached({ timeout: short_wait });
  // The checkbox changes before the server confirms the update.
  await expect(app.locator(".flash-message.success-message")).toContainText(
    "changed login ability of credential",
  );
  await app.logoutAndWait();
  await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
  await app.locator(".login-buttons-list button.dev").click();
  await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
  await app.locator("input[name=name]").pressSequentially(otherCredentialName);
  await app.locator(".login-buttons-list form.dev button[type=submit]").click();
  await expect(app.locator(".credential-login-interstitial .warning-banner")).toBeVisible({
    timeout: short_wait,
  });
  await expect(app.locator(".credential-login-interstitial .warning-banner")).toContainText(
    "is not a login credential",
    { useInnerText: true },
  );
});

test("Test link credential from unused account", async ({ app }) => {
  const firstCredentialName = await app.loginDevAccount();
  const firstCredentialId = crypto
    .createHash("sha256")
    .update("dev:" + firstCredentialName)
    .digest("hex");
  await app.logoutAndWait();
  await app.loginDevAccount();
  await app.goto("/account");
  await expect(app.locator("button.link-new-credential")).toBeVisible({ timeout: short_wait });
  await app.locator("button.link-new-credential").click();
  await expect(app.locator(".login-buttons-list button.dev")).toBeVisible({ timeout: short_wait });
  await app.locator(".login-buttons-list button.dev").click();
  await expect(app.locator("input[name=name]")).toBeVisible({ timeout: short_wait });
  await app.locator("input[name=name]").pressSequentially(firstCredentialName);
  await app.locator(".login-buttons-list form.dev button[type=submit]").click();
  await expect(
    app.locator(".credentials-tabs li[data-credential-id='" + firstCredentialId + "']"),
  ).toBeVisible({ timeout: medium_wait });
  await app.locator(".credentials-tabs li[data-credential-id='" + firstCredentialId + "']").click();
  await expect(
    app.locator("input.toggle-login[data-credential-id='" + firstCredentialId + "']"),
  ).toBeAttached({ timeout: short_wait });
  await expect(
    app.locator("input.toggle-login[data-credential-id='" + firstCredentialId + "']:checked"),
  ).toBeAttached();
});

test("Test LDAP quota lookup returns current value", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionLdapQuotaReturnValue");
});

test("Test email credential link waits for link result", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionEmailCredentialLinkAwaitsFailure");
});

test("Test email token creation and login behavior", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionEmailTokenCreationAndLogin");
});
