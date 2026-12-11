// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2026 Sandstorm contributors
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

import chai from "chai";
import { Readable } from "stream";
import Capnp from "/imports/server/capnp";
import { makeOnData } from "./mail-inbound";

const { assert } = chai;
const EmailRpc = Capnp.importSystem("sandstorm/email.capnp");

function makeDriver() {
  const deliveries = [];
  const lookups = [];
  const warnings = [];
  const onData = makeOnData((publicId, message) => {
    lookups.push(publicId);
    // Exercise the same schema conversion as EmailSendPort.send.
    deliveries.push(Capnp.parse(EmailRpc.EmailMessage,
        Capnp.serialize(EmailRpc.EmailMessage, message)));
  }, (warning) => warnings.push(warning));

  return {
    deliveries, lookups, warnings,
    deliver(raw) {
      return new Promise((resolve, reject) => {
        onData(Readable.from([raw]), { envelope: {
          mailFrom: { address: "bounce@example.org" },
          rcptTo: [{ address: "grain-public-id@example.org" }],
        } }, (err, response) => err ? reject(err) : resolve(response));
      });
    },
  };
}

function message(headers) {
  return headers.concat([
    "Subject: Address group regression",
    "MIME-Version: 1.0",
    "Content-Type: text/plain; charset=UTF-8",
    "", "Test message.",
  ]).join("\r\n");
}

describe("Incoming mail", function () {
  it("deliver an empty To group using the envelope recipient", async function () {
    const driver = makeDriver();
    assert.equal(await driver.deliver(message([
      "From: Sender <sender@example.org>",
      "To: undisclosed-recipients:;",
    ])), "Message delivered");
    assert.deepEqual(driver.lookups, ["grain-public-id"]);
    assert.equal(driver.deliveries.length, 1);
    assert.deepEqual(driver.deliveries[0].to, []);
    assert.deepEqual(driver.deliveries[0].from, {
      address: "sender@example.org", name: "Sender",
    });
  });

  it("preserve group members and individual mailboxes across address headers", async function () {
    const driver = makeDriver();
    const addresses = "Empty:;, Solo <solo@example.org>, " +
        "Team: Alice <alice@example.org>, bob@example.org;";
    await driver.deliver(message([
      `From: ${addresses}`, `Reply-To: ${addresses}`,
      `To: ${addresses}`, `Cc: ${addresses}`, `Bcc: ${addresses}`,
    ]));
    const mail = driver.deliveries[0];
    const expected = [
      { address: "solo@example.org", name: "Solo" },
      { address: "alice@example.org", name: "Alice" },
      { address: "bob@example.org", name: "" },
    ];
    for (const field of ["to", "cc", "bcc"]) assert.deepEqual(mail[field], expected);
    assert.deepEqual(mail.from, expected[0]);
    assert.deepEqual(mail.replyTo, expected[0]);
    assert.equal(driver.warnings.length, 1);
  });
});
