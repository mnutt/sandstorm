import { Meteor } from "meteor/meteor";
import { check } from "meteor/check";

import nodemailer from "nodemailer";

import { globalDb } from "/imports/db-deprecated";

import { smtpDelivery, smtpSettings, smtpTransportOptions } from "./smtp-pool.mjs";

let observing = false;
const delivery = smtpDelivery(async () => {
  const config = await globalDb.collections.settings.findOneAsync({ _id: "smtpConfig" });
  return smtpSettings(config?.value, process.env.MAIL_URL);
}, config => nodemailer.createTransport(smtpTransportOptions(config)), () => observing);

Meteor.startup(function () {
  globalDb.collections.settings.find({ _id: "smtpConfig" }).observeChangesAsync({
    added: delivery.invalidate,
    changed: delivery.invalidate,
    removed: delivery.invalidate,
  }).then(() => { observing = true; }).catch(err => console.error("Failed to observe smtpConfig changes:", err));
});

// From http://emailregex.com/, which claims this is the W3C standard for the HTML input element,
// although their link is broken and I can find no evidence that this is a standard. The page
// lists several regexes, ostensibly in syntaxes intended for different programming languages,
// but each regex is in fact substantially different for no apparent reason.
//
// The most important thing here is that we disallow separators that might allow a user to confuse
// nodemailer into thinking the address is a list. Unfortunately, nodemailer will happily separate
// strings into lists splitting on all kinds of separator characters, such as commas, semicolons,
// etc. This regex should accomplish that both by disallowing the separators, and by disallowing
// multiple @ signs. The rest is for show.
const EMAIL_REGEX = /^[a-zA-Z0-9.!#$%&’*+/=?^_`{|}~-]+@[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*$/;

function validateEmail(email) {
  if (email instanceof Array) {
    email.forEach(validateEmail);
  } else if (typeof email === "object" && "address" in email) {
    validateEmail(email.address);
  } else if (email) {
    check(email, String);

    if (!email.match(EMAIL_REGEX)) {
      throw new Meteor.Error(400, "invalid e-mail address");
    }
  }
}

const rawSend = async function (mailOptions, smtpConfig, beforeDispatch) {
  // Sends an email mailOptions object structured as described in
  // https://github.com/nodemailer/mailcomposer#e-mail-message-fields
  // across the transport described by smtpConfig.

  // For fields that are supposed to be lists of addresses, if only a single string is provided,
  // wrap it in an array. This prevents nodemailer from interpreting the address as a
  // comma-separated list.
  ["from", "to", "cc", "bcc", "replyTo"].forEach(field => {
    validateEmail(mailOptions[field]);
  });

  await delivery.send(mailOptions, smtpConfig, beforeDispatch);
};

// New API doc comment below
/**
 * @summary Send an email. Throws an `Error` on failure to contact mail server
 * or if mail server returns an error. All fields should match
 * [RFC5322](http://tools.ietf.org/html/rfc5322) specification.
 * @locus Server
 * @param {Object} options
 * @param {String} options.from "From:" address (required)
 * @param {String|String[]} options.to,cc,bcc,replyTo
 *   "To:", "Cc:", "Bcc:", and "Reply-To:" addresses
 * @param {String} [options.subject]  "Subject:" line
 * @param {String} [options.text|html] Mail body (in plain text or HTML)
 * @param {Object} [options.headers] Dictionary of custom headers
 * @param {Object} [options.smtpConfig] SMTP server to use. Otherwise defaults to configured one.
 * @param {String} [options.smtpConfig.hostname] SMTP server hostname.
 * @param {Number} [options.smtpConfig.port] SMTP server port.
 * @param {Object} [options.smtpConfig.auth] SMTP server authentication tokens.  Optional.
 * @param {String} [options.smtpConfig.auth.user] Username of user to log in to SMTP server as.  Optional.
 * @param {String} [options.smtpConfig.auth.pass] Password of user to log in to SMTP server as.  Optional.
 * @param {Object} [options.attachments] Attachments. See:
 *   https://github.com/nodemailer/mailcomposer/tree/v0.1.15#add-attachments
 * @param {String} [options.envelopeFrom] Envelope sender.
 */
const send = async function (options) {
  // Unpack options
  const {
    from,
    to,
    cc,
    bcc,
    replyTo,
    subject,
    text,
    html,
    envelopeFrom,
    headers,
    attachments,
    smtpConfig,
  } = options;

  const opts = {
    from,
    to,
    cc,
    bcc,
    replyTo,
    subject,
    text,
    html,
    headers,
    attachments,
  };

  if (envelopeFrom) {
    opts.envelope = {
      from: envelopeFrom,
      to,
      cc,
      bcc,
    };
  }

  await rawSend(opts, smtpConfig);
};

export { send, rawSend };

// TODO(cleanup): Remove this once globalThis.BlackrockPayments code finds a better way to import it.
global.SandstormEmail = { send };
