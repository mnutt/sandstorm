import { randomUUID } from "node:crypto";
import { open, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { Readable } from "node:stream";
import { parseIncomingMime } from "./inbound-mail-mime.mjs";
import { maxMailBytes, smtpError } from "./inbound-mail-queue.mjs";

// smtp-server keeps each accepted address object in this transaction's envelope.
export function inboundSmtpOptions(queue, encode, wakeWorker) {
  const receiving = new WeakMap();
  let previous = Promise.resolve();
  return {
    onRcptTo(address, session, callback) {
      queue.recipient(address.address).then(binding => {
        address.mailbox = binding;
        callback();
      }, error => callback(error.responseCode ? error : smtpError(451, "Mailbox lookup unavailable")));
    },
    onClose(session) {
      // smtp-server unpipes the DATA stream on disconnect without ending it.
      receiving.get(session)?.destroy();
    },
    onData(stream, session, callback) {
      receiving.set(session, stream);
      const receive = async () => {
        // Keep DATA acquisition independent across sockets. An unlinked file
        // is reclaimed even if Meteor exits during receipt or MIME conversion.
        const filename = path.join(tmpdir(), "sandstorm-inbound-" + randomUUID());
        const file = await open(filename, "wx+", 0o600);
        try {
          await unlink(filename);
          let size = 0;
          for await (const chunk of stream.iterator({ destroyOnReturn: false })) {
            size += chunk.length;
            await file.writeFile(chunk);
          }
          const turn = previous;
          let release;
          previous = new Promise(resolve => { release = resolve; });
          await turn;
          try {
            async function* readSpool() {
              for (let position = 0; position < size;) {
                const buffer = Buffer.allocUnsafe(Math.min(64 * 1024, size - position));
                const { bytesRead } = await file.read(buffer, 0, buffer.length, position);
                if (!bytesRead) throw new Error("Incomplete SMTP spool");
                position += bytesRead;
                yield buffer.subarray(0, bytesRead);
              }
            }
            const bytes = await encode(Readable.from(readSpool()), session.envelope.mailFrom.address || "");
            if (bytes.length > maxMailBytes) throw smtpError(552, "Mail exceeds RPC size limit");
            const bindings = new Map(session.envelope.rcptTo.map(({ mailbox }) => [mailbox.grainId, mailbox]));
            await queue.enqueue(bytes, [...bindings.values()]);
          } finally {
            release();
          }
        } finally {
          await file.close();
        }
      };
      receive().then(() => {
        callback(null, "Message queued");
        wakeWorker();
      }, error => {
        stream.resume(); // Drain a failed spool so smtp-server can finish the transaction.
        callback(error.responseCode ? error : smtpError(451, "Could not queue incoming mail"));
      }).finally(() => { receiving.delete(session); });
    },
  };
}

export async function encodeIncomingMail(raw, envelopeSender, host, serialize, limit = maxMailBytes) {
  const mail = await parseIncomingMime(raw, limit);
  const header = key => mail.headers.get(key);
  const list = value => !value ? [] : [].concat(value);
  const addressList = header => list(header).flatMap(part => part.value || []);
  const attachments = mail.attachments.map(file => {
    const filename = (file.filename || "attachment.bin").replace(/[\x00-\x1f\x7f]/g, "")
        .replace(/["\\]/g, ch => "\\" + ch);
    return { contentType: file.contentType, contentId: file.contentId,
      contentDisposition: (file.contentDisposition || "attachment") + '; filename="' + filename + '"',
      content: file.content };
  });
  const message = {
    date: String(BigInt((header("date") || new Date()).getTime()) * 1000000n),
    from: addressList(header("from"))[0] || { address: envelopeSender },
    to: addressList(header("to")), cc: addressList(header("cc")), bcc: addressList(header("bcc")),
    replyTo: addressList(header("reply-to"))[0] || {},
    messageId: header("message-id") || randomUUID() + "@" + host,
    references: list(header("references")), inReplyTo: list(header("in-reply-to")),
    subject: header("subject") || "", text: mail.text || null, html: mail.html || null, attachments,
  };
  // Count the remaining represented fields before copying them to the native
  // builder. Data and Text strings are a lower bound on the final framed size.
  const addresses = [message.from, message.replyTo, ...message.to, ...message.cc, ...message.bcc];
  const strings = [message.subject, message.messageId, message.text, message.html,
    ...message.references, ...message.inReplyTo];
  let size = attachments.reduce((sum, part) => sum + part.content.length +
      Buffer.byteLength(part.contentId || "") + Buffer.byteLength(part.contentType || "") +
      Buffer.byteLength(part.contentDisposition), 0);
  for (const value of strings) size += Buffer.byteLength(value || "");
  for (const addr of addresses) size += Buffer.byteLength(addr.address || "") + Buffer.byteLength(addr.name || "");
  if (size > limit) throw smtpError(552, "Mail exceeds RPC size limit");
  const bytes = serialize(message);
  if (bytes.length > limit) throw smtpError(552, "Mail exceeds RPC size limit");
  return bytes;
}
