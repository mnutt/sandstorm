// Companion to the Rust queue test. The caller owns the disposable replica set.
import assert from "node:assert/strict";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { InboundMailQueue } from "../shell/imports/server/drivers/inbound-mail-queue.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || path.join(root, "build/dev");
const require = createRequire(import.meta.url);
const { MongoClient } = require(path.join(build, "shell-build/bundle/programs/server/npm/node_modules/meteor/npm-mongo/node_modules/mongodb"));
const capnp = require(path.join(build, "bundle/node_modules/capnp.js"));
const { EmailMessage } = capnp.import(path.join(build, "bundle/usr/include/sandstorm/email.capnp"));
const [mode, uri, dbName] = process.argv.slice(2);
assert.ok(["enqueue", "consume"].includes(mode));
assert.ok(["127.0.0.1", "localhost"].includes(new URL(uri).hostname));
assert.equal(dbName, "inbound_mail_interop");
const client = new MongoClient(uri);
try {
  const queue = new InboundMailQueue(client, client.db(dbName));
  await queue.ensureIndexes();
  if (mode === "enqueue") {
    const binding = await queue.recipient("interop-public@example.test");
    assert.deepEqual(binding, { grainId: "interop-grain", ownerId: "interop-owner", publicId: "interop-public" });
    const data = capnp.serialize(EmailMessage, { subject: "From Meteor", attachments: [{
      contentType: "application/octet-stream", contentDisposition: 'attachment; filename="one.bin"', content: Buffer.from([1, 2, 3]),
    }] });
    await queue.enqueue(data, [binding]);
  } else {
    let calls = 0;
    const job = await queue.claim();
    assert.ok(job);
    await queue.deliver(job, async job => {
      calls++;
      assert.equal(job.grainId, "interop-grain");
      const email = capnp.parse(EmailMessage, await queue.payload(job.messageId));
      assert.equal(email.subject, "From Rust");
      assert.deepEqual(email.attachments[0].content, Buffer.from([1, 2, 3]));
    });
    assert.equal(calls, 1);
    assert.equal(await queue.jobs.findOne({ _id: job._id }), null);
  }
} finally {
  await client.close();
}
