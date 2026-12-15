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
const { short_wait } = require("../utils");
// Tests the `IpNetwork` and `IpInterface` capabilities using the sandstorm-test-python app.
// The app's source code is hosted at https://github.com/sandstorm-io/sandstorm-test-python.
const IP_INTERFACE_TEST_PORT = parseInt(process.env.IP_INTERFACE_TEST_PORT, 10) || "30027";
// Covers IpNetwork and IpInterface capability behavior using the test app.

test("Test Ip Networking", async ({ app }) => {
  await app.loginDevAccount(null, true);
  await app.installApp(
    "https://dl.sandstorm.org/testapps/test-11.spk",
    "9e431ec70f1ee66901bb73f48687f485",
    "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#powerbox-request-ipnetwork")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-ipnetwork").click();
  app.parentFrame();
  await expect(
    app.locator(".popup.request .candidate-cards .powerbox-card button[data-card-id=frontendref-ipnetwork]"),
  ).toBeVisible({ timeout: short_wait });
  await app
    .locator(".popup.request .candidate-cards .powerbox-card button[data-card-id=frontendref-ipnetwork]")
    .click();
  await app.grainFrame();
  await expect(app.locator("span.token")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-ip-network input[type=text]")).toBeVisible({ timeout: short_wait });
  await app.locator("form.test-ip-network input[type=text]").pressSequentially("http://example.com");
  await app.locator("form.test-ip-network button").click();
  await expect(app.locator("form.test-ip-network div.result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-ip-network div.result")).toContainText("Example Domain", {
    useInnerText: true,
  });
  app.parentFrame();
});

test("Test Ip Interface", async ({ app }) => {
  await app.loginDevAccount(null, true);
  await app.installApp(
    "https://dl.sandstorm.org/testapps/test-11.spk",
    "9e431ec70f1ee66901bb73f48687f485",
    "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh",
  );
  await expect(app.locator("#grainTitle")).toContainText("Untitled Test App test page", {
    useInnerText: true,
  });
  await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
  await app.grainFrame();
  await expect(app.locator("#powerbox-request-ipinterface")).toBeVisible({ timeout: short_wait });
  await app.locator("#powerbox-request-ipinterface").click();
  app.parentFrame();
  await expect(
    app.locator(
      ".popup.request .candidate-cards .powerbox-card button[data-card-id=frontendref-ipinterface]",
    ),
  ).toBeVisible({ timeout: short_wait });
  await app
    .locator(".popup.request .candidate-cards .powerbox-card button[data-card-id=frontendref-ipinterface]")
    .click();
  await app.grainFrame();
  await expect(app.locator("span.token")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-ip-interface input[type=number]")).toBeVisible({ timeout: short_wait });
  await app
    .locator("form.test-ip-interface input[type=number]")
    .pressSequentially(String(IP_INTERFACE_TEST_PORT));
  await app.locator("form.test-ip-interface button").click();
  await expect(app.locator("form.test-ip-interface div.result")).toBeVisible({ timeout: short_wait });
  await expect(app.locator("form.test-ip-interface div.result")).toContainText("listening on", {
    useInnerText: true,
  });
  app.parentFrame();
  await assertTcpConnection(IP_INTERFACE_TEST_PORT, "tcptest");
  await app.grainFrame();
  await expect(app.locator("form.test-ip-interface input[disabled]")).not.toBeAttached({
    timeout: short_wait,
  });
  await expect(app.locator("form.test-ip-interface div.result")).toContainText("success", {
    useInnerText: true,
  });
  app.parentFrame();
});

async function assertTcpConnection(port, expected) {
  const socket = require("node:net").createConnection({ port });
  socket.setTimeout(10000, () => socket.destroy(new Error("Timed out waiting for TCP data")));
  const chunks = [];
  for await (const chunk of socket) chunks.push(chunk);
  expect(Buffer.concat(chunks).toString()).toBe(expected);
}
