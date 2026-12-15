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

const { expect, sequence } = require("../fixtures");
const { short_wait, medium_wait } = require("../utils");

sequence((step) => {
  let grainId;

  step("Install and launch test app", async (app) => {
    // test-3 introduces the JSON-formatted renderTemplate output
    await app.loginDevAccount();
    await app.installApp(
      "https://dl.sandstorm.org/testapps/test-7.spk",
      "281d3ffbc93933001d6b28e44ffac615",
      "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh",
    );
    await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
      useInnerText: true,
    });
    await app.grainFrame();
    await expect(app.locator("#randomId")).toBeAttached({ timeout: medium_wait });
    await expect(app.locator("#randomId")).toContainText("initial state", { useInnerText: true });
    app.parentFrame();
    const grainUrl = app.page.url();
    const expectedGrainPrefix = app.baseURL + "/grain/";
    expect(grainUrl.lastIndexOf(expectedGrainPrefix, 0) === 0, "url looks like a grain URL").toBeTruthy();
    grainId = grainUrl.slice(expectedGrainPrefix.length);
  });

  step("Test setPath", async (app) => {
    const expectedUrl = app.baseURL + "/grain/" + grainId + "/#setpath";
    await app.grainFrame();
    await app.locator("#setPath").click();
    app.parentFrame();
    await expect(app.page).toHaveURL(expectedUrl);
    // Should link-sharing links be expected to also hold the current path?
    // If they don't, it's hard to link to specific pages in multi-page apps.
    // If they do, it might be surprising or problematic if the current view
    // is a more-privileged page than what you intend to share access to.
  });

  step("Test setTitle", async (app) => {
    const randomValue = "" + Math.random();
    await app.grainFrame();
    await app.locator("#title").pressSequentially(randomValue);
    await app.locator("#setTitle").click();
    app.parentFrame();
    await expect.poll(() => app.page.title().then((t) => t.slice(0, randomValue.length))).toBe(randomValue);
  });

  step("Test setTitle to blank", async (app) => {
    await app.grainFrame();
    await app.locator("#title").clear();
    await app.locator("#setTitle").click();
    app.parentFrame();
    // The title ends up starting with ·, which is the separator between the (empty) requested
    // title and the server title.
    await expect(app.page).toHaveTitle(/^·/);
  });

  step("Test startSharing", async (app) => {
    await app.grainFrame();
    await app.locator("#startSharing").click();
    app.parentFrame();
    await expect(app.locator(".popup.share")).toBeVisible({ timeout: short_wait });
    await app.locator("button.close-popup").click();
    await expect(app.locator(".popup.share")).not.toBeAttached({ timeout: short_wait });
  });

  step("Test startSharing with pathname and hash", async (app) => {
    const linkLabel = "Test startSharing with pathname and hash";
    await app.grainFrame();
    // Post a startSharing message to open the sharing popup.
    await app.frame.evaluate(() => {
      window.parent.postMessage({ startSharing: { hash: "hash123", pathname: "pathname/123" } }, "*");
    });
    app.parentFrame();
    // Get the link without sending e-mail.
    await expect(app.locator("#shareable-link-tab-header")).toBeVisible({ timeout: short_wait });
    await app.locator("#shareable-link-tab-header").click();
    // Lable this link
    await expect(app.locator("input.label")).toBeVisible({ timeout: short_wait });
    await app.locator("input.label").pressSequentially(linkLabel);
    await app.locator(".new-share-token").evaluate((form) => form.requestSubmit());
    // Get link from a#share-token-text.  Check for hash and pathname.
    await expect(app.locator("#share-token-text")).toBeVisible({ timeout: short_wait });
    await expect(app.locator("#share-token-text")).toContainText("/pathname/123#hash123", {
      useInnerText: true,
    });
    // Find the link and remove it.
    await app.locator("button.who-has-access").click();
    await expect(app.locator("table.shared-links")).toBeVisible({ timeout: short_wait });
    await expect(app.locator("table.shared-links tr:last-child span.token-petname")).toContainText(
      linkLabel,
      { useInnerText: true },
    );
    await app.locator("table.shared-links tr:last-child button.revoke-token").click();
    // Close the sharing popup.
    await app.locator("button.close-popup").click();
    await expect(app.locator(".popup.share")).not.toBeAttached({ timeout: short_wait });
  });

  step("Test showConnectionGraph", async (app) => {
    await app.grainFrame();
    await app.locator("#showConnectionGraph").click();
    app.parentFrame();
    await expect(app.locator(".popup.who-has-access")).toBeVisible({ timeout: short_wait });
    await app.locator("button.close-popup").click();
    await expect(app.locator(".popup.who-has-access")).not.toBeAttached({ timeout: short_wait });
  });

  step("Test renderTemplate", async (app) => {
    await app.grainFrame();
    await app.locator("#renderTemplate").click();
    await expect(app.locator("#template-frame[data-rendered=true]")).toBeVisible({ timeout: short_wait });
    await app.enterFrame("#template-frame[data-rendered=true]");
    const renderedTemplate = await app.locator("#text").innerText();
    const tokenInfo = JSON.parse(renderedTemplate);
    expect(typeof tokenInfo).toEqual("object");
    expect(typeof tokenInfo.token).toEqual("string");
    expect(typeof tokenInfo.host).toEqual("string");
    // Now, verify that we can actually use the API token.
    // Inject some JS into the browser that does an XHR and returns the body.
    const responseText = await app.frame.evaluate(
      ([tokenInfo]) =>
        new Promise((done) => {
          const token = tokenInfo.token;
          const host = tokenInfo.host;
          const xhr = new XMLHttpRequest();
          xhr.onreadystatechange = function () {
            if (xhr.readyState == 4) {
              if (xhr.status === 200) {
                done(xhr.responseText);
              } else {
                done(null);
              }
            }
          };
          const apiUrl = window.location.protocol + "//" + host;
          xhr.open("GET", apiUrl, true);
          xhr.setRequestHeader("Authorization", "Bearer " + token);
          xhr.send();
        }),
      [tokenInfo],
    );
    expect(typeof responseText).toEqual("string");
    const resp = JSON.parse(responseText);
    expect(resp.state).toEqual("initial state\n");
    app.parentFrame();
    app.parentFrame();
  });
});
