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
  step("Install and launch test app", async (app) => {
    await app.loginDevAccount();
    // Test app code: https://github.com/kentonv/apihost-testapp
    await app.installApp(
      "https://dl.sandstorm.org/testapps/apihost-testapp.spk",
      "1c3b4825b0f383c0641c01fdbc47dc07",
      "w304h9n5rjx1pzfa8e4guheue5mq3dkwv63aajy1rscupw6e38mh",
    );
    await expect(app.locator("#grainTitle")).toContainText("Untitled ApiHost test app instance", {
      useInnerText: true,
    });
    await app.grainFrame();
    await expect(app.locator("iframe")).toBeAttached({ timeout: medium_wait });
    app.parentFrame();
    const grainUrl = app.page.url();
    const expectedGrainPrefix = app.baseURL + "/grain/";
    expect(grainUrl.lastIndexOf(expectedGrainPrefix, 0) === 0, "url looks like a grain URL").toBeTruthy();
  });

  step("Test renderTemplate with static host info", async (app) => {
    await app.grainFrame();
    await expect(app.locator("iframe[src]")).toBeVisible({ timeout: short_wait });
    await app.enterFrame("iframe[src]");
    await expect(app.locator("#text")).toBeAttached({ timeout: short_wait });
    const renderedTemplate = await app.locator("#text").innerText();
    const endpoint = renderedTemplate.split("#")[0];
    // Inject some JS into the browser that does an XHR and returns the body.
    const resource = await app.frame.evaluate(
      ([endpoint]) =>
        new Promise((done) => {
          const xhr = new XMLHttpRequest();
          xhr.onreadystatechange = function () {
            if (xhr.readyState == 4) {
              if (xhr.status === 200) {
                done({
                  type: xhr.getResponseHeader("Content-Type"),
                  content: xhr.responseText,
                });
              } else {
                done(null);
              }
            }
          };
          xhr.open("GET", endpoint + "/test.static", true);
          xhr.send();
        }),
      [endpoint],
    );
    expect(typeof resource).toEqual("object");
    expect(resource.type).toEqual("text/plain");
    expect(resource.content).toEqual("test static resource");
    // Also test an OPTIONS request.
    const options = await app.frame.evaluate(
      ([endpoint]) =>
        new Promise((done) => {
          const xhr = new XMLHttpRequest();
          xhr.onreadystatechange = function () {
            if (xhr.readyState == 4) {
              if (xhr.status === 200) {
                done({
                  dav: xhr.getResponseHeader("DAV"),
                });
              } else {
                done(null);
              }
            }
          };
          xhr.open("OPTIONS", endpoint, true);
          xhr.send();
        }),
      [endpoint],
    );
    expect(typeof options).toEqual("object");
    expect(options.dav).toEqual("1, calendar-access");
    app.parentFrame();
    app.parentFrame();
  });
});
