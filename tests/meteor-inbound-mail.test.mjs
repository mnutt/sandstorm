// build/dev/bundle/bin/node --test tests/meteor-inbound-mail.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { Readable, PassThrough } from "node:stream";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { InboundMailQueue } from "../shell/imports/server/drivers/inbound-mail-queue.mjs";
import { inboundSmtpOptions, encodeIncomingMail } from "../shell/imports/server/drivers/inbound-mail-smtp.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || path.join(root, "build/dev");
const require = createRequire(import.meta.url);
const { MongoClient } = require(path.join(build, "shell-build/bundle/programs/server/npm/node_modules/meteor/npm-mongo/node_modules/mongodb"));
const { SMTPServer } = require(path.join(root, "shell/node_modules/smtp-server"));
const nodemailer = require("nodemailer");
const capnp = require(path.join(build, "bundle/node_modules/capnp.js"));
const { EmailMessage } = capnp.import(path.join(build, "bundle/usr/include/sandstorm/email.capnp"));

test("Meteor SMTP admits recipients independently and durably transfers mail to its workers", async t => {
  const listener = net.createServer().listen(0, "127.0.0.1");
  await once(listener, "listening");
  const port = listener.address().port;
  await new Promise(resolve => listener.close(resolve));
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "smtp-queue-"));
  const mongo = spawn(path.join(build, "bundle/bin/mongod7"), ["--dbpath", dir, "--port", String(port),
    "--bind_ip", "127.0.0.1", "--replSet", "fixture", "--nounixsocket", "--wiredTigerCacheSizeGB", "0.25"], { stdio: "ignore" });
  const client = new MongoClient("mongodb://127.0.0.1:" + port + "/?directConnection=true");
  t.after(async () => {
    await client.close();
    const done = once(mongo, "exit");
    mongo.kill();
    await done;
    await fs.rm(dir, { recursive: true, force: true });
  });
  const admin = client.db("admin");
  assert.equal((await admin.command({ serverStatus: 1 })).pid, mongo.pid);
  await admin.command({ replSetInitiate: { _id: "fixture", members: [{ _id: 0, host: "127.0.0.1:" + port }] } });
  while (!(await admin.command({ hello: 1 })).isWritablePrimary) await new Promise(resolve => setTimeout(resolve, 25));
  const db = client.db("fixture");
  const queue = new InboundMailQueue(client, db);
  await queue.ensureIndexes();
  await queue.grains.insertMany(["a", "b"].map(id => ({ _id: id, publicId: id, userId: "owner" })));
  const options = inboundSmtpOptions(queue, (raw, sender) => encodeIncomingMail(raw, sender, "host",
      message => capnp.serialize(EmailMessage, message)), () => {});
  const server = new SMTPServer({ ...options, disabledCommands: ["AUTH", "STARTTLS"], authOptional: true });
  server.listen(0, "127.0.0.1");
  await once(server.server, "listening");
  t.after(() => new Promise(resolve => server.close(resolve)));
  const transport = nodemailer.createTransport({ port: server.server.address().port, host: "127.0.0.1" });
  const info = await transport.sendMail({ envelope: { from: "", to: ["a@example.test", "absent@example.test", "b@example.test"] },
    from: "sender@example.test", subject: "Queue test", text: "First line", attachments: [
      { filename: "large.bin", content: Buffer.alloc(1024 * 1024 + 42, 17) },
    ] });
  assert.deepEqual(info.rejected, ["absent@example.test"]);
  assert.equal(info.rejectedErrors[0].responseCode, 550);
  assert.equal(await queue.jobs.countDocuments(), 2);
  assert.equal(await queue.chunks.countDocuments(), 2);
  const deliveries = [];
  const worker = new InboundMailQueue(client, db);
  const first = await worker.claim();
  await worker.deliver(first, async job => {
    const msg = capnp.parse(EmailMessage, await worker.payload(job.messageId));
    assert.equal(msg.subject, "Queue test");
    assert.equal(msg.text.trim(), "First line");
    assert.equal(msg.attachments[0].content.length, 1024 * 1024 + 42);
    deliveries.push(job.grainId);
  });
  assert.equal(await worker.jobs.countDocuments(), 1);
  const failed = await worker.claim();
  await worker.deliver(failed, async () => { throw new Error("Temporary app disconnect"); });
  assert.equal(await worker.claim(), null);
  assert.equal(await worker.messages.countDocuments(), 1);
  await worker.jobs.updateOne({ _id: failed._id }, { $set: { nextAttempt: new Date(0) } });
  const retry = await worker.claim();
  assert.equal(retry.attempt, 2);
  assert.equal(await worker.ownsLease(failed), false);
  await worker.finish(failed);
  assert.equal(await worker.jobs.countDocuments(), 1);
  await worker.deliver(retry, async job => { deliveries.push(job.grainId); });
  assert.deepEqual(deliveries.sort(), ["a", "b"]);
  assert.equal(await worker.jobs.countDocuments(), 0);
  assert.equal(await worker.messages.countDocuments(), 0);
  assert.equal(await worker.chunks.countDocuments(), 0);
  // A temporarily unavailable recipient yields immediately to the next due job.
  const payload = capnp.serialize(EmailMessage, { subject: "After pause" });
  await queue.enqueue(payload, [await queue.recipient("a@host")]);
  await queue.grains.updateOne({ _id: "a" }, { $set: { trashed: new Date() } });
  await assert.rejects(queue.recipient("a@host"), { responseCode: 451 });
  await queue.enqueue(payload, [await queue.recipient("b@host")]);
  const paused = await worker.claim();
  await worker.deliver(paused, () => assert.fail("paused grain received mail"));
  const healthy = await worker.claim();
  assert.equal(healthy.grainId, "b");
  await worker.deliver(healthy, async () => {});
  assert.ok(await worker.nextAttempt() > new Date());
  await queue.grains.updateOne({ _id: "a" }, { $unset: { trashed: 1 } });
  await worker.jobs.updateOne({ _id: paused._id }, { $set: { nextAttempt: new Date(0) } });
  await worker.deliver(await worker.claim(), async () => {});
  await queue.enqueue(capnp.serialize(EmailMessage, { subject: "Before transfer" }), [await queue.recipient("a@host")]);
  await db.collection("grains").updateOne({ _id: "a" }, { $set: { userId: "replacement" } });
  let called = false;
  await worker.deliver(await worker.claim(), async () => { called = true; });
  assert.equal(called, false);
  assert.equal(await worker.jobs.countDocuments(), 0);
});

test("a slow DATA sender leaves other receivers free, and replies wait for commit", async () => {
  let finish;
  const commit = new Promise(resolve => { finish = resolve; });
  let started;
  const enqueuing = new Promise(resolve => { started = resolve; });
  const opts = inboundSmtpOptions({ enqueue: () => { started(); return commit; } }, async raw => {
    const chunks = [];
    for await (const chunk of raw) chunks.push(chunk);
    return Buffer.concat(chunks);
  }, () => {});
  const session = () => ({ envelope: { mailFrom: { address: "" }, rcptTo: [{ mailbox: { grainId: "a" } }] } });
  const abandoned = session();
  const run = (stream, s) => new Promise((resolve, reject) => opts.onData(stream, s, err => err ? reject(err) : resolve()));
  const stuck = run(new PassThrough(), abandoned);
  const rejected = assert.rejects(stuck);
  let acknowledged = false;
  const good = run(Readable.from([Buffer.from("message")]), session()).then(() => { acknowledged = true; });
  await enqueuing;
  assert.equal(acknowledged, false);
  finish();
  await good;
  opts.onClose(abandoned);
  await rejected;
});

test("decoded MIME budget stops text, HTML and attachments during input and preserves CID alternatives", async () => {
  const encode = (raw, limit) => encodeIncomingMail(raw, "sender@example.test", "host",
      msg => capnp.serialize(EmailMessage, msg), limit);
  for (const header of ["Content-Type: text/plain", "Content-Type: text/html",
    'Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename="one.bin"']) {
    let chunksRead = 0;
    const input = Readable.from((async function* () {
      yield Buffer.from(header + "\r\n\r\n");
      for (let i = 0; i < 512; i++) {
        chunksRead++;
        yield Buffer.from("a".repeat(4094) + "\r\n");
      }
    })());
    await assert.rejects(encode(input, 8192), { responseCode: 552 });
    assert.ok(chunksRead < 512, header);
  }
  const upper = Buffer.from("Subject: " + "a".repeat(2000) + "\r\n\r\nhello");
  await assert.rejects(encode(upper, 500), { responseCode: 552 });
  // The existing mailsplit per-node header bound is a permanent MIME refusal.
  const largeHeader = Buffer.from("X-Notes: notes\r\n" + (" " + "x".repeat(990) + "\r\n").repeat(1060) +
      "\r\nbody\r\n");
  await assert.rejects(encode(largeHeader, 8192), { responseCode: 552, message: "Mail exceeds MIME structure limit" });
  const parts = ["Content-Type: multipart/related; boundary=outer", "", "--outer",
    "Content-Type: multipart/alternative; boundary=choice", "", "--choice", "Content-Type: text/plain",
    "", "plain body", "--choice", "Content-Type: text/html", "", '<p>html body<img src="cid:logo"></p>',
    "--choice--", "--outer", "Content-Type: image/png", "Content-ID: <logo>", "Content-Transfer-Encoding: base64",
    "", "AQID", "--outer--", ""];
  const raw = Buffer.from(parts.join("\r\n"));
  const bytes = await encode(raw, 8192);
  const mail = capnp.parse(EmailMessage, bytes);
  assert.equal(mail.text, "plain body");
  assert.match(mail.html, /data:image\/png;base64,AQID/);
  assert.deepEqual(mail.attachments[0].content, Buffer.from([1, 2, 3]));
  await assert.rejects(encode(raw, bytes.length - 1), { responseCode: 552 });
  assert.equal((await encode(raw, bytes.length)).length, bytes.length);
});
