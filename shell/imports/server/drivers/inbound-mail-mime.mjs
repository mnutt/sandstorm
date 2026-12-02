// mailparser's public attachment stream exposes decoded bytes. Inline text is
// collected internally before its public text event; observe the same decoded
// stream that its collector reads (including charset and format=flowed).
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { MailParser } from "mailparser";
import { smtpError } from "./inbound-mail-queue.mjs";

const tooLarge = () => smtpError(552, "Mail exceeds RPC size limit");

class BudgetedMailParser extends MailParser {
  constructor(limit) {
    super();
    this.remaining = limit;
    // During final flush mailparser can finish its outer stream even if the
    // inner MIME splitter rejected the last part. Propagate that parse failure.
    this.splitter.on("error", error => this.destroy(error));
  }

  charge(bytes) {
    this.remaining -= bytes;
    if (this.remaining < 0) throw tooLarge();
  }

  processChunk(data, done) {
    super.processChunk(data, done);
    if (data.type !== "node" || !this.curnode.contentStream) return;
    let previousCR = false;
    this.curnode.contentStream.on("data", value => {
      if (this.destroyed) return;
      const chunk = Buffer.isBuffer(value) ? value : Buffer.from(value);
      let length = chunk.length;
      // mailparser normalizes CRLF to LF before publishing the body.
      for (let i = chunk.indexOf(10); i >= 0; i = chunk.indexOf(10, i + 1)) {
        if (i ? chunk[i - 1] === 13 : previousCR) length--;
      }
      if (chunk.length) previousCR = chunk[chunk.length - 1] === 13;
      try {
        this.charge(length);
      } catch (error) {
        this.destroy(error);
      }
    });
  }
}

// Use mailparser's MIME tree and body rendering. Retain simpleParser's inline
// image conversion, checking the expansion of every occurrence before allocating it.
function inlineImages(html, attachments, available) {
  if (!html) return html;
  let size = Buffer.byteLength(html);
  if (size > available) throw tooLarge();
  const images = new Map();
  for (const part of attachments) {
    if (part.cid && /^image\/[\w]+$/i.test(part.contentType) && !images.has(part.cid)) images.set(part.cid, part);
  }
  const reference = /\bcid:([^'"\s]{1,256})/g;
  for (const [match, cid] of html.matchAll(reference)) {
    const part = images.get(cid);
    if (part) size += Buffer.byteLength("data:" + part.contentType + ";base64,") +
        4 * Math.ceil(part.content.length / 3) - Buffer.byteLength(match);
  }
  if (size > available) throw tooLarge();
  const urls = new Map();
  return html.replace(reference, (match, cid) => {
    const part = images.get(cid);
    if (!part) return match;
    if (!urls.has(cid)) urls.set(cid, "data:" + part.contentType + ";base64," + part.content.toString("base64"));
    return urls.get(cid);
  });
}

export async function parseIncomingMime(raw, limit) {
  const parser = new BudgetedMailParser(limit);
  const input = Buffer.isBuffer(raw) ? Readable.from([raw]) : raw;
  const attachments = [];
  let attachmentBytes = 0;
  let text, html;
  // Consume both halves of the object-mode transform concurrently. pipeline
  // tears down the input on size failure or a disconnected spool file.
  await pipeline(input, parser, async parts => {
    for await (const part of parts) {
      if (part.type === "text") {
        text = part.text;
        html = part.html;
      } else if (part.type === "attachment") {
        const chunks = [];
        let size = 0;
        for await (const chunk of part.content) {
          parser.charge(chunk.length);
          size += chunk.length;
          chunks.push(chunk);
        }
        attachmentBytes += size;
        part.content = Buffer.concat(chunks, size);
        attachments.push(part);
        part.release();
      }
    }
  }).catch(error => {
    if (error.code === "EMAXLEN") throw smtpError(552, "Mail exceeds MIME structure limit");
    throw error;
  });
  const remaining = limit - attachmentBytes - Buffer.byteLength(text || "");
  if (remaining < 0) throw tooLarge();
  return { headers: parser.headers || new Map(), text, html: inlineImages(html, attachments, remaining), attachments };
}
