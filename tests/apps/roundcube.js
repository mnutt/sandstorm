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

const { expect, sequence } = require("../fixtures");
const { short_wait, medium_wait, long_wait } = require("../utils");

sequence((step) => {
  step("Install", async (app) => {
    await app.loginDevAccount();
    await app.installApp(
      "https://dl.sandstorm.org/testapps/roundcube-6.spk",
      "373a821a7a9cde5b13258922046fe217",
      "0qhha1v9ne1p42s5jw7r6qq6rt5tcx80zpg1f5ptsg7ryr4hws1h",
    );
    await expect(app.locator("#grainTitle")).toContainText("Untitled Roundcube mailbox", {
      useInnerText: true,
    });
  });

  step("Incoming Mail", async (app) => {
    await expect(app.locator(".grain-frame")).toBeVisible({ timeout: short_wait });
    await app.grainFrame();
    await expect(app.locator(".button-settings")).toBeVisible({ timeout: short_wait });
    // Roundcube seems to swallow the click if you click while it's doing the initial mailbox load AJAX, sadly.
    await app.frame.waitForFunction(() => window.rcmail && !window.rcmail.busy);
    await app.locator(".button-settings").click();
    await expect(app.locator("#settings-tabs .identities > a")).toBeVisible({ timeout: short_wait });
    await app.locator("#settings-tabs .identities > a").click();
    await expect(app.locator("#identities-table")).toBeVisible({ timeout: short_wait });
    const result = await app.locator("#identities-table #rcmrow2 .mail").innerText();
    await sendEmail(
      {
        from: "test@example.com",
        to: result, // XXX This should be the grain publicId email.
        subject: "Hello world email",
        body: "Hello world!",
        html: "<b>Hello world!</b>",
      },
      long_wait,
    );
    await app.locator("#toplogo").click();
    await expect(app.locator(".mailbox.inbox > a")).toBeVisible({ timeout: medium_wait });
    await app.locator(".mailbox.inbox > a").click();
    // Refresh until the message reaches the mailbox.
    await expect(async () => {
      await app.frame.waitForFunction(() => !window.rcmail.busy);
      await app.locator(".mailbox.inbox > a").click();
      await expect(app.locator("#messagelist tbody tr:nth-child(1)")).toBeVisible({ timeout: 1000 });
    }).toPass({ timeout: medium_wait });
    await expect(app.locator("#messagelist tbody tr:nth-child(1) .subject")).toContainText(
      "Hello world email",
      { useInnerText: true },
    );
  });

  step("Sending Mail", async (app) => {
    const to = "test@example.com";
    const subject = "Hello world response";
    const text = "Hello world!";
    await app.locator(".compose").click();
    await expect(app.locator("#composebody")).toBeVisible({ timeout: short_wait });
    await app.locator("table.compose-headers tr:nth-child(2) textarea").pressSequentially(to);
    await app.locator("table.compose-headers tr:nth-child(8) input").pressSequentially(subject);
    await app.locator("#composebody").pressSequentially(text);
    await receiveEmail(app.locator(".send"), {
      to: to,
      subject: subject,
      // Roundcube appends a line containing ".". smtp-server correctly
      // reverses SMTP dot-stuffing; the old simplesmtp harness exposed the
      // doubled wire representation instead.
      text: text + "\n.\n",
    });
  });
});

async function sendEmail({ body, ...message }, timeout) {
  const transport = require("nodemailer").createTransport({
    host: "127.0.0.1",
    port: Number(process.env.SMTP_LISTEN_PORT) || 30025,
    secure: false,
    ignoreTLS: true,
    connectionTimeout: timeout,
    socketTimeout: timeout,
  });
  try {
    await transport.sendMail({ ...message, text: body });
  } finally {
    transport.close();
  }
}

async function receiveEmail(button, expected) {
  const { SMTPServer } = require("smtp-server");
  const { simpleParser } = require("mailparser");
  const { once } = require("node:events");
  const server = new SMTPServer({
    banner: "Sandstorm Testing Mail Server",
    socketTimeout: 10000,
    closeTimeout: 500,
    disabledCommands: ["AUTH", "STARTTLS"],
    onData(stream, session, done) {
      simpleParser(stream).then((mail) => {
        done();
        server.emit("mail", mail);
      }, done);
    },
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(Number(process.env.SMTP_OUTGOING_PORT) || 30026, "127.0.0.1", resolve);
  });
  try {
    const [[mail]] = await Promise.all([
      once(server, "mail", { signal: AbortSignal.timeout(10000) }),
      button.click(),
    ]);
    expect(mail.to.value[0].address).toBe(expected.to);
    expect(mail.subject).toBe(expected.subject);
    expect(mail.text).toBe(expected.text);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
}
