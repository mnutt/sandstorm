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

import { unique } from "/imports/shared/collection-utils";
import { Random } from "meteor/random";
import { simpleParser } from "mailparser";

import Url from "url";

const ROOT_URL = Url.parse(process.env.ROOT_URL);
const HOSTNAME = ROOT_URL.hostname;

// Mailparser represents RFC 5322 groups as { name, group: [...] }, but EmailAddress only
// supports individual mailboxes. Flatten groups (including empty ones) and copy only schema fields.
function normalizeAddresses(header) {
  const result = [];
  const append = (entries) => {
    entries.forEach((entry) => {
      if (Array.isArray(entry.group)) {
        append(entry.group);
      } else {
        result.push({ address: entry.address, name: entry.name || "" });
      }
    });
  };
  // Repeated address headers can be represented as an array of AddressObjects.
  const headers = Array.isArray(header) ? header : [header];
  headers.forEach((value) => append((value && value.value) || []));
  return result;
}

// Keep SMTP parsing and envelope routing independent of the running grain backend.
export function makeOnData(deliver, reportError = console.error) {
  return (req, session, callback) => {
    simpleParser(req).then((mail) => {
      // Extract the 'from' address.
      const fromAddresses = normalizeAddresses(mail.from);
      let from;
      if (fromAddresses.length > 0) {
        // The schema accepts only one sender. Take the first mailbox after expanding groups.
        from = fromAddresses[0];
      } else {
        // The 'From:' header has no mailboxes. We'll use the bounce address instead,
        // with the caveat that this is sometimes *not* the original sender
        // but rather some intermediate agent (e.g. a mailing list daemon). See:
        //   http://en.wikipedia.org/wiki/Bounce_address
        // TODO(someday): Is this really right, or should we report a blank address instead?
        from = { address: session.envelope.mailFrom.address || "", name: "" };
      }

      let attachments = [];
      if (mail.attachments) {
        attachments = mail.attachments.map((attachment) => {
          let disposition = attachment.contentDisposition || "attachment";
          disposition += ';\n\tfilename="' + (attachment.filename || "attachment.bin") + '"';
          return {
            contentType: attachment.contentType,
            contentDisposition: disposition,
            contentId: attachment.contentId,
            content: attachment.content,
          };
        });
      }

      const replyTo = normalizeAddresses(mail.replyTo);
      if (replyTo.length > 1) {
        reportError("More than one reply-to address was received in an email.");
      }

      const to = normalizeAddresses(mail.to);
      const cc = normalizeAddresses(mail.cc);
      const bcc = normalizeAddresses(mail.bcc);
      const references = Array.isArray(mail.references)
          ? mail.references
          : (mail.references ? [mail.references] : []);
      const inReplyTo = Array.isArray(mail.inReplyTo)
          ? mail.inReplyTo
          : (mail.inReplyTo ? [mail.inReplyTo] : []);

      const mailMessage = {
        // Note that converting the date to nanoseconds actually goes outside the range of
        // integers that Javascript can represent precisely. But this is OK because dates aren't
        // precise anyway.
        date: (mail.date || new Date()).getTime() * 1000000,
        from: from,
        to: to,
        cc: cc,
        bcc: bcc,
        // Like From, Reply-To accepts only one mailbox in the current schema.
        replyTo: replyTo[0] || {},
        messageId: mail.messageId || Random.id() + "@" + HOSTNAME,
        references: references,
        inReplyTo: inReplyTo,
        subject: mail.subject || "",
        text: mail.text || null,
        html: mail.html || null,
        attachments: attachments,
      };

      // Get list of grain IDs.
      const grainPublicIds = unique(session.envelope.rcptTo.map((deliverTo) => {
        // smtp-server already validates that the address contains an @.
        // To simplify things, we ignore the hostname part of the address and assume that the
        // message would not have been sent here if it weren't intended for our host. Usually
        // there will be an nginx frontend verifying hostnames anyway. Grain public IDs are
        // globally unique anyway, so an e-mail meant for another server presumably won't match
        // any ID at this one anyway.
        const { address } = deliverTo;
        return address.slice(0, address.indexOf("@"));
      }));

      // Deliver to each grain in parallel.
      return Promise.all(grainPublicIds.map((publicId) => {
        return deliver(publicId, mailMessage);
      }));
    }).then(() => {
      callback(null, "Message delivered");
    }, (err) => {
      reportError("E-mail delivery failure:", err.stack);
      const mailErr = new Error(err.message);
      mailErr.responseCode = 451;
      callback(mailErr);
    });
  };
}
