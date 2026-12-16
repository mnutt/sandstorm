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

import { Meteor } from "meteor/meteor";
import { Match, check } from "meteor/check";
import { awaitRpc } from "../abortable-rpc.mjs";
import { MongoInternals } from "meteor/mongo";
import { InboundMailQueue, startMailWorkers } from "./inbound-mail-queue.mjs";
import { encodeIncomingMail, inboundSmtpOptions } from "./inbound-mail-smtp.mjs";
import { Accounts } from "meteor/accounts-base";

import { SMTPServer } from "smtp-server";

import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";
import { PersistentImpl } from "/imports/server/persistent";
import { admitGrainMail } from "/imports/server/grain-mail";
import { rawSend } from "/imports/server/email";
import { inMeteor } from "/imports/server/async-helpers";
import { makeHackSessionContext } from "/imports/server/hack-session";

import Crypto from "crypto";
import Net from "net";
import Url from "url";
import Stream from "stream";
import Capnp from "/imports/server/capnp";

const EmailRpc = Capnp.importSystem("sandstorm/email.capnp");
const EmailImpl = Capnp.importSystem("sandstorm/email-impl.capnp");
const EmailSendPort = EmailRpc.EmailSendPort;

const ROOT_URL = Url.parse(process.env.ROOT_URL);
const HOSTNAME = ROOT_URL.hostname;

const RECIPIENT_LIMIT = 20;

// smtp-server@1.x assigns to Writable.closed, but recent Node versions expose it as getter-only.
// Add a no-op setter to keep legacy smtp-server compatible during Meteor 3 migration.
const writableClosedDescriptor = Object.getOwnPropertyDescriptor(Stream.Writable.prototype, "closed");
if (writableClosedDescriptor &&
    writableClosedDescriptor.get &&
    !writableClosedDescriptor.set &&
    writableClosedDescriptor.configurable) {
  Object.defineProperty(Stream.Writable.prototype, "closed", {
    configurable: true,
    enumerable: writableClosedDescriptor.enumerable,
    get: writableClosedDescriptor.get,
    set(value) {
      this._sandstormWritableClosedCompat = value;
    },
  });
}

try {
  const smtpStreamModule = Npm.require("smtp-server/lib/smtp-stream");
  const SMTPStream = smtpStreamModule.SMTPStream || smtpStreamModule.default || smtpStreamModule;
  if (SMTPStream && SMTPStream.prototype &&
      !Object.getOwnPropertyDescriptor(SMTPStream.prototype, "closed")) {
    Object.defineProperty(SMTPStream.prototype, "closed", {
      configurable: true,
      enumerable: false,
      get() {
        return !!this._sandstormSmtpStreamClosedCompat;
      },
      set(value) {
        this._sandstormSmtpStreamClosedCompat = !!value;
      },
    });
  }
} catch (err) {
  console.warn("Failed applying SMTPStream.closed compatibility shim:", err && err.message);
}

if (process.env.HTTP_GATEWAY === "local" &&
    !global.sandstormListenCapabilityStream) {
  // TODO(cleanup): This is supposed to come from meteor-bundle-main.js but that doesn't actually
  //   run in dev-mode servers.
  const { Pipe, constants: PipeConstants } = process.binding('pipe_wrap');

  global.sandstormListenCapabilityStream = function (fd, cb) {
    var pipe = new Pipe(PipeConstants.IPC);
    pipe.open(fd);
    pipe.onread = function (size, buf, handle) {
      if (handle) {
        cb(new Net.Socket({ handle: handle }));
      }
    };
    pipe.readStart();
  }
}

async function deliverIncomingMail(queue, job) {
  const signal = AbortSignal.timeout(60000);
  const { supervisor } = await globalThis.globalBackend.continueGrain(job.grainId, { signal, mailbox: job });
  let view, session, port;
  try {
    signal.throwIfAborted();
    ({ view } = await awaitRpc(supervisor.getMainView(), signal));
    const context = makeHackSessionContext(job.grainId, null, null, null,
        { mailbox: { owner: job.ownerId, publicId: job.publicId } });
    ({ session } = await awaitRpc(view.newSession({}, context, "0xc3b5ced7344b04a6",
        Capnp.serialize(EmailRpc.EmailAddress, {})), signal));
    port = session.castAs(EmailSendPort);
    const message = Capnp.parse(EmailRpc.EmailMessage, await queue.payload(job.messageId, signal));
    const state = await queue.mailboxState(job, signal);
    if (state === "gone") return;
    if (state !== "active") throw new Error("Mailbox temporarily unavailable");
    if (!await queue.ownsLease(job, signal)) throw new Error("Mail delivery lease expired");
    signal.throwIfAborted();
    await awaitRpc(port.send(message), signal);
  } finally {
    port?.close();
    session?.close();
    view?.close();
    supervisor.close();
  }
}

Meteor.startup(async function () {
  const { client, db } = MongoInternals.defaultRemoteCollectionDriver().mongo;
  const queue = new InboundMailQueue(client, db);
  await queue.ensureIndexes();
  const wakeWorker = startMailWorkers(queue, job => inMeteor(() => deliverIncomingMail(queue, job)));
  const server = new SMTPServer({
    banner: "Sandstorm Mail Server",
    authOptional: true,
    disabledCommands: ["STARTTLS", "AUTH"],
    ...inboundSmtpOptions(queue, (raw, sender) => encodeIncomingMail(raw, sender, HOSTNAME,
        message => Capnp.serialize(EmailRpc.EmailMessage, message)), wakeWorker),
  });

  if (process.env.HTTP_GATEWAY === "local") {
    // Gateway running locally, connecting over unix socketpair via SCM_RIGHTS transfer.
    global.sandstormListenCapabilityStream(
        parseInt(process.env.SANDSTORM_SMTP_LISTEN_HANDLE), socket => {
      server.connect(socket);
    });
  } else {
    server.listen({ fd: parseInt(process.env.SANDSTORM_SMTP_LISTEN_HANDLE) });
  }
});

globalThis.hackSendEmail = (session, email) => {
  return inMeteor((async function () {
    let recipientCount = 0;
    recipientCount += email.to ? email.to.length : 0;
    recipientCount += email.cc ? email.cc.length : 0;
    recipientCount += email.bcc ? email.bcc.length : 0;
    if (recipientCount > RECIPIENT_LIMIT) {
      throw new Error(
          "Sorry, Sandstorm currently only allows you to send an e-mail to " + RECIPIENT_LIMIT +
          " recipients at a time, for spam control. Consider setting up a mailing list. " +
          "Please feel free to contact us if this is a problem for you.");
    }

    const publicId = await session._getPublicId();
    const grainAddress = publicId + "@" + HOSTNAME;

    // Overwrite the 'from' address with the grain's address.
    if (!email.from) {
      email.from = {
        address: grainAddress,
      };
    }

    // Unpack fields
    const { from, to, cc, bcc, replyTo, subject, text, html } = email;

    const options = {
      from,
      to,
      cc,
      bcc,
      replyTo,
      subject,
      text,
      html,
      envelope: {
        from: grainAddress,
        to,
        cc,
        bcc,
      },
    };

    const headers = {};
    if (email.messageId) {
      headers["message-id"] = email.messageId;
    }

    if (email.references) {
      headers["references"] = email.references; // jscs:ignore requireDotNotation
    }

    if (email.inReplyTo) {
      headers["in-reply-to"] = email.inReplyTo;
    }

    if (email.date) {
      const date = new Date(email.date / 1000000);
      if (!isNaN(date.getTime())) { // Check to make sure date is valid
        headers["date"] = date.toUTCString(); // jscs:ignore requireDotNotation
      }
    }

    options.headers = headers;

    if (email.attachments) {
      const attachments = [];
      email.attachments.forEach((attachment) => {
        attachments.push({
          filename: false, // Tell nodemailer not to generate a new filename.
          cid: attachment.contentId,
          contentType: attachment.contentType,
          contentDisposition: attachment.contentDisposition,
          content: attachment.content,
        });
      });
      options.attachments = attachments;
    }

    const ownerSender = from.address === grainAddress ? undefined : from.address;
    if (typeof from.address !== "string" || recipientCount === 0) throw new Error("Missing sender or recipient.");
    await rawSend(options, undefined, () => admitGrainMail(globalDb, session, publicId, ownerSender));
  }).bind(this)).catch((err) => {
    console.error("Error sending e-mail:", err.stack);
    throw err;
  });
};

class EmailVerifierImpl extends PersistentImpl {
  constructor(db, saveTemplate, params) {
    super(db, saveTemplate);
    this._id = params.id;
    this._services = params.services;
  }

  getId() {
    return { id: new Buffer(this._id, "base64") };
  }

  verifyEmail(tabId, verification) {
    return globalThis.unwrapFrontendCap(verification, "verifiedEmail", (verification) => {
      if (verification.tabId !== tabId.toString("hex")) {
        throw new Error("VerifiedEmail is from a different tab");
      }

      if (this._services) {
        // Since this verifier is restricted to specific services, only indicate a match if the
        // VerifiedEmail was for the correct verifier ID. (If our _services is null, then we
        // match all services, and therefore all VerifiedEmails.)
        if (verification.verifierId !== this._id) {
          throw new Error("VerifierEmail is for a different EmailVerifier.");
        }
      }

      return verification.address;
    });
  }
}

class VerifiedEmailImpl extends PersistentImpl {
  constructor(db, saveTemplate) {
    super(db, saveTemplate);
  }
}

async function getVerifiedEmails(db, userId, verifierId) {
  // Get all of the email addresses verified as belonging to the given user using the given
  // verifier.

  let services = null;
  let couldAddAnother = true;

  if (verifierId) {
    const verifier = await db.collections.apiTokens.findOneAsync(
        { "frontendRef.emailVerifier.id": verifierId });
    if (!verifier) return []; // invalid verifier
    const verifierInfo = verifier.frontendRef.emailVerifier;

    if (verifierInfo.services) {
      // Limit to the listed services.
      services = {};
      verifierInfo.services.forEach(service => services[service] = true);
      couldAddAnother = !!services.email;
    }
  }

  const user = await Meteor.users.findOneAsync(userId);
  const emails = {};  // map address -> true, for uniquification

  const credentials = await Meteor.users.find({
    _id: { $in: SandstormDb.getUserCredentialIds(user) },
  }).fetchAsync();
  const ldapEmailField = await db.getLdapEmailFieldAsync();
  credentials.forEach(credential => {
    if (!services || services[SandstormDb.getServiceName(credential)]) {
      SandstormDb.getVerifiedEmailsForCredential(credential, ldapEmailField)
          .forEach(email => { emails[email.email] = true; });
    }
  });

  return { emails: Object.keys(emails), couldAddAnother };
}

// TODO(cleanup): Meteor.startup() needed because 00-startup.js runs *after* code in subdirectories
//   (ugh).
Meteor.startup(() => {
  globalThis.globalFrontendRefRegistry.register({
    frontendRefField: "emailVerifier",
    typeId: EmailRpc.EmailVerifier.typeId,

    restore(db, saveTemplate, params) {
      return new Capnp.Capability(new EmailVerifierImpl(db, saveTemplate, params),
                                  EmailImpl.PersistentEmailVerifier);
    },

    async validate(db, session, value) {
      check(value, { services: Match.Optional([String]) });

      const services = value.services;
      if (services) {
        services.forEach(service => {
          if (!Accounts.loginServices[service]) {
            throw new Error("No such login service: " + service);
          }
        });
      }

      value.id = Crypto.randomBytes(16).toString("base64");

      return {
        descriptor: { tags: [{ id: EmailRpc.EmailVerifier.typeId }] },
        requirements: [],
        frontendRef: value,
      };
    },

    query(db, userId, value) {
      const results = [];

      results.push({
        _id: "emailverifier-all",
        frontendRef: { emailVerifier: {} },
        cardTemplate: "emailVerifierPowerboxCard",
      });

      for (const name in Accounts.loginServices) {
        if (Accounts.loginServices[name].isEnabled()) {
          results.push({
            _id: "emailverifier-" + name,
            frontendRef: { emailVerifier: { services: [name] } },
            cardTemplate: "emailVerifierPowerboxCard",
          });
        }
      }

      return results;
    },
  });

  globalThis.globalFrontendRefRegistry.register({
    frontendRefField: "verifiedEmail",
    typeId: EmailRpc.VerifiedEmail.typeId,

    restore(db, saveTemplate) {
      return new Capnp.Capability(new VerifiedEmailImpl(db, saveTemplate),
                                  EmailImpl.PersistentVerifiedEmail);
    },

    async validate(db, session, value) {
      check(value, { verifierId: Match.Optional(String), address: String });

      if (!session.userId) {
        throw new Meteor.Error(403, "Not logged in.");
      }

      // Verify that the address actually belongs to the user.

      const verifiedEmails = await getVerifiedEmails(db, session.userId, value.verifierId);
      if (!verifiedEmails.emails.includes(value.address)) {
        throw new Meteor.Error(403, "User has no such verified address");
      }

      // Add the session's tabId.
      value.tabId = session.tabId;

      // Build the descriptor, which contains the verifier ID.
      const tagValue = value.verifierId &&
          Capnp.serialize(EmailRpc.VerifiedEmail.PowerboxTag,
              { verifierId: new Buffer(value.verifierId, "hex") });

      return {
        descriptor: { tags: [{ id: EmailRpc.VerifiedEmail.typeId, value: tagValue }] },
        requirements: [],
        frontendRef: value,
      };
    },

    async query(db, userId, value) {
      const verifierId = value &&
           Capnp.parse(EmailRpc.VerifiedEmail.PowerboxTag, value).verifierId.toString("base64");
      const verified = await getVerifiedEmails(db, userId, verifierId);
      const result = verified.emails.map(address => ({
        _id: "email-" + address,
        frontendRef: { verifiedEmail: { verifierId, address } },
        cardTemplate: "verifiedEmailPowerboxCard",
        searchTerms: [address],
      }));

      if (verified.couldAddAnother) {
        result.push({
          _id: "email-add-a-new-one",
          frontendRef: { verifiedEmail: { verifierId }, },
          cardTemplate: "addNewVerifiedEmailPowerboxCard",
          configureTemplate: "addNewVerifiedEmailPowerboxConfiguration",
        });
      }

      return result;
    },
  });
});
