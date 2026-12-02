// Shared with the standalone SMTP worker. Each SMTP transaction publishes one
// unpacked, segment-framed EmailMessage and one independently leased job per grain.
import { randomUUID } from "node:crypto";

export const maxMailBytes = 64 * 1024 * 1024 - 2048;
const chunkSize = 1024 * 1024;
const transaction = { writeConcern: { w: "majority" }, readConcern: { level: "snapshot" } };

export function smtpError(responseCode, message) {
  return Object.assign(new Error(message), { responseCode });
}

function paused(grain) {
  return grain.suspended === true || "trashed" in grain || "rustPendingUpgrade" in grain;
}

export class InboundMailQueue {
  constructor(client, db) {
    this.client = client;
    this.grains = db.collection("grains");
    this.messages = db.collection("sandstormInboundMail");
    this.chunks = db.collection("sandstormInboundMailChunks");
    this.jobs = db.collection("sandstormInboundMailJobs");
  }

  async ensureIndexes() {
    await Promise.all([
      this.chunks.createIndex({ messageId: 1, index: 1 }, { unique: true }),
      this.jobs.createIndex({ nextAttempt: 1 }),
    ]);
  }

  async recipient(address) {
    const publicId = address.split("@")[0];
    const grain = await this.grains.findOne({ publicId }, { readConcern: { level: "majority" },
      readPreference: "primary", projection: { userId: 1, suspended: 1, trashed: 1, rustPendingUpgrade: 1 } });
    if (!grain) throw smtpError(550, "Mailbox unavailable");
    if (paused(grain)) throw smtpError(451, "Mailbox temporarily unavailable");
    return { grainId: grain._id, ownerId: grain.userId, publicId };
  }

  async enqueue(bytes, recipients) {
    if (!bytes.length || bytes.length > maxMailBytes) throw smtpError(552, "Mail exceeds RPC size limit");
    if (!recipients.length) throw smtpError(451, "No accepted recipients");
    const messageId = randomUUID();
    const jobs = recipients.map(binding => ({ ...binding, _id: randomUUID(), messageId,
      nextAttempt: new Date(), lease: null, attempt: 0 }));
    const chunks = [];
    for (let i = 0; i < bytes.length; i += chunkSize) {
      chunks.push({ messageId, index: chunks.length, bytes: bytes.subarray(i, i + chunkSize) });
    }
    await this.client.withSession(session => session.withTransaction(async () => {
      await this.messages.insertOne({ _id: messageId, format: "capnp-email-v1",
        chunks: chunks.length, size: bytes.length, remaining: jobs.length }, { session });
      await this.chunks.insertMany(chunks, { session });
      await this.jobs.insertMany(jobs, { session });
    }, transaction));
  }

  async payload(messageId, signal) {
    const meta = await this.messages.findOne({ _id: messageId, format: "capnp-email-v1" }, { signal });
    if (!meta || !Number.isSafeInteger(meta.size) || meta.size < 1 || meta.size > maxMailBytes ||
        meta.chunks !== Math.ceil(meta.size / chunkSize)) throw new Error("Invalid queued message");
    const result = Buffer.alloc(meta.size);
    let offset = 0;
    let index = 0;
    const cursor = this.chunks.find({ messageId }, { sort: { index: 1 }, batchSize: 1, promoteBuffers: true, signal });
    try {
      for await (const row of cursor) {
        if (row.index !== index++ || row.bytes.length !== Math.min(chunkSize, result.length - offset)) {
          throw new Error("Invalid queued message chunk");
        }
        row.bytes.copy(result, offset);
        offset += row.bytes.length;
      }
    } finally {
      await cursor.close();
    }
    if (offset !== result.length || index !== meta.chunks) throw new Error("Incomplete queued message");
    return result;
  }

  async finish(job) {
    await this.client.withSession(session => session.withTransaction(async () => {
      const removed = await this.jobs.deleteOne({ _id: job._id, lease: job.lease }, { session });
      if (!removed.deletedCount) return;
      const meta = await this.messages.findOneAndUpdate({ _id: job.messageId, remaining: { $gt: 0 } },
          { $inc: { remaining: -1 } }, { session, returnDocument: "after", includeResultMetadata: false });
      if (!meta) throw new Error("Missing queued message");
      if (!meta.remaining) {
        await this.chunks.deleteMany({ messageId: job.messageId }, { session });
        await this.messages.deleteOne({ _id: job.messageId }, { session });
      }
    }, transaction));
  }

  async ownsLease(job, signal) {
    return !!await this.jobs.findOne({ _id: job._id, lease: job.lease, nextAttempt: { $gt: new Date() } },
        { projection: { _id: 1 }, signal });
  }

  async mailboxState({ grainId, ownerId, publicId }, signal) {
    const grain = await this.grains.findOne({ _id: grainId, userId: ownerId, publicId },
        { projection: { suspended: 1, trashed: 1, rustPendingUpgrade: 1 }, readConcern: { level: "majority" }, readPreference: "primary", signal });
    if (!grain) return "gone";
    return paused(grain) ? "paused" : "active";
  }

  async nextAttempt() {
    const row = await this.jobs.findOne({ nextAttempt: { $type: "date" } }, { sort: { nextAttempt: 1 }, projection: { _id: 0, nextAttempt: 1 } });
    return row?.nextAttempt;
  }

  claim() {
    return this.jobs.findOneAndUpdate({ nextAttempt: { $lte: new Date() } },
        { $set: { lease: randomUUID(), nextAttempt: new Date(Date.now() + 120000) }, $inc: { attempt: 1 } },
        { sort: { nextAttempt: 1 }, returnDocument: "after", includeResultMetadata: false, writeConcern: { w: "majority" } });
  }

  async deliver(job, send) {
    try {
      const state = await this.mailboxState(job);
      if (state === "paused") throw new Error("Mailbox temporarily unavailable");
      if (state === "active") await send(job);
      await this.finish(job);
    } catch (error) {
      // Once a send begins, a lost acknowledgment is ambiguous. Retry only this
      // recipient, with the same Message-ID, after a bounded backoff.
      const delay = Math.min(3600000, 1000 * 2 ** Math.min(job.attempt, 12));
      await this.jobs.updateOne({ _id: job._id, lease: job.lease },
          { $set: { lease: null, nextAttempt: new Date(Date.now() + delay) } });
      console.warn("Inbound mail recipient deferred:", error.message);
    }
  }
}

// Poll infrequently for work from another shell. Local enqueues wake immediately;
// the earliest scheduled retry has its own timer. Idle polls only read the index.
export function startMailWorkers(queue, send) {
  let running = false, pending = false, active = 0, timer;
  function wake() {
    pending = true;
    clearTimeout(timer);
    if (!running && active < 2) void pump();
  }
  async function pump() {
    running = true;
    try {
      while (pending && active < 2) {
        pending = false;
        const next = await queue.nextAttempt();
        const wait = next ? Math.min(60000, next.getTime() - Date.now()) : 60000;
        if (wait > 0) {
          clearTimeout(timer);
          timer = setTimeout(wake, wait);
        } else {
          const job = await queue.claim();
          if (job) {
            active++;
            void queue.deliver(job, send).catch(error => {
              console.error("Inbound mail queue completion failed:", error.message);
            }).finally(() => { active--; wake(); });
          }
          pending = true;
        }
      }
    } catch (error) {
      console.error("Inbound mail queue unavailable:", error.message);
      timer = setTimeout(wake, 5000);
    } finally {
      running = false;
    }
  }
  wake();
  return wake;
}
