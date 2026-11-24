import crypto from "crypto";
import Url from "url";

import { Meteor } from "meteor/meteor";
import { Match, check } from "meteor/check";
import { Random } from "meteor/random";
import { Accounts } from "meteor/accounts-base";
import { SHA256 } from "meteor/sha";

import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";
import { send as sendEmail } from "/imports/server/email";

const V1_ROUNDS = 4096; // Selected to take ~5msec at creation time (2016) on a developer's laptop.
const V1_KEYSIZE = 32; // 256 bits / 8 bits/byte = 32 bytes
const V1_HASHFUNC = "sha512";
// ^ hash function used with pbkdf2.  Chosen to be different from the function which maps the token
// to the value stored in the database.  Note that the first thing that pbkdf2 does is
// HMAC(HASHFUNC, key, salt), and the first thing that HMAC does is either pad or hash the key to
// make it the appropriate width.  The result is that knowing sha256(key) and the salt is possibly
// sufficient to reconstruct the output of pbkdf2().
const V1_CIPHER = "AES-256-CTR"; // cipher used

const TOKEN_EXPIRATION_MS = 60 * 60 * 1000;
let tokenEmailSender = sendEmail;

export function setTokenEmailSenderForTests(sender) {
  tokenEmailSender = sender || sendEmail;
}

const cleanupExpiredTokens = async function () {
  await Meteor.users.updateAsync({
    "services.email.tokens.createdAt": {
      $lt: new Date(Date.now() - TOKEN_EXPIRATION_MS),
    },
  }, {
    $pull: {
      "services.email.tokens": {
        createdAt: { $lt: new Date(Date.now() - TOKEN_EXPIRATION_MS) },
      },
    },
  }, {
    multi: true,
  });
};

Meteor.startup(() => {
  cleanupExpiredTokens().catch((err) => {
    console.error("Failed to clean up expired email tokens:", err);
  });
});
// Tokens can actually last up to 2 * TOKEN_EXPIRATION_MS
SandstormDb.periodicCleanup(TOKEN_EXPIRATION_MS, () => {
  cleanupExpiredTokens().catch((err) => {
    console.error("Failed to clean up expired email tokens:", err);
  });
});

const hashToken = (token) => {
  return {
    digest: SHA256(token),
    algorithm: "sha-256",
  };
};

const checkToken = function (tokens, token) {
  // Looks for an object in `tokens` with `algorithm` and `digest` fields matching those in `token`.
  // Returns the matching object, if one is found, or undefined if none match.
  let foundToken = undefined;
  tokens.forEach(function (userToken) {
    if ((userToken.algorithm === token.algorithm) &&
       (userToken.digest === token.digest)) {
      foundToken = userToken;
    }
  });

  return foundToken;
};

const consumeToken = async function (user, token) {
  const hashedToken = hashToken(token);
  const foundToken = checkToken(user.services.email.tokens || [], hashedToken);
  if (!foundToken || +foundToken.createdAt <= Date.now() - TOKEN_EXPIRATION_MS) return undefined;
  const consumed = await Meteor.users.updateAsync({ _id: user._id,
    "services.email.tokens": { $elemMatch: { ...hashedToken, createdAt: { $gt: new Date(Date.now() - TOKEN_EXPIRATION_MS) } } },
  }, { $pull: { "services.email.tokens": hashedToken } });
  return consumed ? foundToken : undefined;
};

const makeBox = function (token, plaintext) {
  // Encrypt plaintext symmetrically with a key derived from token.  Returns an object with
  // ciphertext and associated data needed to decrypt later.

  // Produce a symmetric key.  Note that the token itself does not have sufficient entropy to
  // be used as a key directly, so we need to use a KDF with a strong random salt.
  // In the fullness of time, it might be nice to move away from using a KDF (which blocks the whole
  // node process) in favor of the token itself having enough entropy to serve as the key itself.
  // This would require lengthening the token, which would make the manual-code-entry workflow
  // worse, so I'm punting on that for now.
  const salt = Random.secret(16);
  const key = crypto.pbkdf2Sync(token, salt, V1_ROUNDS, V1_KEYSIZE, V1_HASHFUNC);
  const iv = crypto.randomBytes(16);
  const cipher = crypto.createCipheriv(V1_CIPHER, key, iv);
  let ciphertext = cipher.update(new Buffer(plaintext, "binary"));
  return {
    version: 1,
    salt: salt,
    iv: iv.toString("base64"),
    boxedValue: ciphertext.toString("base64"),
  };
};

const tryUnbox = function (box, secret) {
  if (box) {
    if (box.version === 1) {
      const key = crypto.pbkdf2Sync(secret, box.salt, V1_ROUNDS, V1_KEYSIZE, V1_HASHFUNC);
      const iv = new Buffer(box.iv, "base64");
      const cipher = crypto.createDecipheriv(V1_CIPHER, key, iv);
      const cipherText = new Buffer(box.boxedValue, "base64");
      const plaintext = cipher.update(cipherText);
      return plaintext.toString("binary");
    }
  }

  // If no box was provided, or it was of an unknown version, return no data.
  return;
};

// Handler to login with a token.
export const emailTokenLoginHandler = async function (options) {
  if (!options.email) {
    return undefined; // don't handle
  }

  if (!Accounts.loginServices.email.isEnabled()) {
    throw new Meteor.Error(403, "Email login service is disabled.");
  }

  options = options.email;
  check(options, {
    email: String,
    token: String,
  });

  const user = await Meteor.users.findOneAsync({
    "services.email.email": options.email,
  }, {
    fields: {
      "services.email": 1,
    },
  });

  if (!user) {
    console.error("User not found:", options.email);
    return {
      error: new Meteor.Error(403, "User not found"),
    };
  }

  if (!user.services.email.tokens) {
    console.error("User has no token set:", options.email);
    return {
      error: new Meteor.Error(403, "User has no token set"),
    };
  }

  const tokenString = options.token.trim();
  const maybeToken = await consumeToken(user, tokenString);
  if (!maybeToken) {
    console.error("Token not found:", options.email);
    return {
      error: new Meteor.Error(403, "Invalid authentication code"),
    };
  }

  // Attempt to decrypt the resumePath, if provided.
  const resumePath = tryUnbox(maybeToken.secureBox, tokenString);

  return {
    userId: user._id,
    options: {
      resumePath,
    },
  };
};

Accounts.registerLoginHandler("email", emailTokenLoginHandler);

const makeTokenUrl = function (email, token, options, accountId) {
  if (options.linking) {
    return options.rootUrl + "/_emailLinkCredential/" + encodeURIComponent(email) + "/" +
      encodeURIComponent(token) + "/" + accountId +
      "?allowLogin=" + options.linking.allowLogin;
  } else {
    return options.rootUrl + "/_emailLogin/" + encodeURIComponent(email) + "/" + encodeURIComponent(token);
  }
};

///
/// EMAIL VERIFICATION
///
const sendTokenEmail = async function (db, email, token, options, accountId) {
  let subject;
  let text;

  const rootHostname = Url.parse(options.rootUrl).hostname;

  if (!options.linking) {
    subject = "Log in to " + rootHostname;
    text = "To confirm this email address on ";
  } else {
    subject = "Confirm this email address on " + rootHostname;
    text = "To confirm this email address on ";
  }

  text = text + rootHostname + ", click on the following link:\n\n" +
      makeTokenUrl(email, token, options, accountId) + "\n\n" +
      "Alternatively, enter the following one-time authentication code into the log-in form:\n\n" +
      token;

  const sendOptions = {
    to:  email,
    from: { name: await globalDb.getServerTitleAsync(), address: await db.getReturnAddressAsync() },
    subject: subject,
    text: text,
  };

  await tokenEmailSender(sendOptions);
};

const parsedRootUrl = Url.parse(process.env.ROOT_URL);
///
/// CREATING USERS
///
// returns the user id
export const createAndEmailTokenForUser = async function (db, email, options, accountId = null) {
  check(email, String);
  check(options, {
    resumePath: String,
    linking: Match.Optional({ allowLogin: Boolean }),
    rootUrl: String,
  });

  const parsedUrl = Url.parse(options.rootUrl);
  const standaloneHost = await db.collections.standaloneDomains.findOneAsync({ _id: parsedUrl.hostname });
  if ((parsedUrl.hostname !== parsedRootUrl.hostname ||
       parsedUrl.protocol !== parsedRootUrl.protocol) &&
      !standaloneHost) {
    // Ignore port and only check hostname/protocol since IE will differ from other browsers and
    // sometimes include port 80/443 and sometimes won't
    throw new Meteor.Error(400, "rootUrl is not valid");
  }

  const atIndex = email.indexOf("@");
  if (atIndex === -1) {
    throw new Meteor.Error(400, "No @ symbol was found in your email");
  }

  let user = await Meteor.users.findOneAsync({ "services.email.email": email },
                                              { fields: { "services.email": 1 } });
  let userId;

  // TODO(someday): make this shorter, and handle requests that try to brute force it.
  // Alternately, require using the link over copy/pasting the code, and crank up the entropy.
  const token = Random.id(12);
  const tokenObj = hashToken(token);
  tokenObj.createdAt = new Date();
  tokenObj.secureBox = makeBox(token, options.resumePath);

  if (user) {
    if (user.services.email.tokens && user.services.email.tokens.length > 2) {
      throw new Meteor.Error(
        "alreadySentEmailToken",
        "It looks like we sent a log in email to this address not long " +
        "ago. Please use the one that was already sent (check your spam folder if you can't find " +
        "it), or wait a while and try again.");
    }

    userId = user._id;

    await Meteor.users.updateAsync({ _id: user._id }, { $push: { "services.email.tokens": tokenObj } });
  } else {
    const options = {};
    user = {
      services: {
        email: {
          tokens: [tokenObj],
          email: email,
        },
      },
    };

    userId = await Accounts.insertUserDoc(options, user);
  }

  try {
    await sendTokenEmail(db, email, token, options, accountId);
  } catch (error) {
    // A failed delivery must not use up the pending-code allowance. Remove only
    // this attempt's code, preserving any previously delivered codes.
    await Meteor.users.updateAsync({ "services.email.email": email },
        { $pull: { "services.email.tokens": hashToken(token) } });
    console.error("Login email delivery failed:", error.code || error.name || "unknown");
    throw new Meteor.Error(503,
        "Could not send the email. Ask the server administrator to check outgoing SMTP settings, then try again.");
  }

  return userId;
};

export async function verifyEmailCredentialForAccount(accountId, email, token, beforeWrite = async () => {}) {
    check(email, String);
    check(token, String);
    const account = await Meteor.users.findOneAsync({ _id: accountId });
    if (!account || !account.loginCredentials) {
      throw new Meteor.Error(403, "Must be logged in to an account to link an email credential.");
    }

    const credential = await Meteor.users.findOneAsync({ "services.email.email": email },
                                                       { fields: { "services.email": 1 } });
    if (!credential) {
      throw new Meteor.Error(403, "Invalid authentication code.");
    }

    await beforeWrite();
    const maybeToken = await consumeToken(credential, token.trim());
    if (!maybeToken) {
      throw new Meteor.Error(403, "Invalid authentication code.");
    }

    return { credentialId: credential._id, resumePath: tryUnbox(maybeToken.secureBox, token) };
}

export async function linkEmailCredentialForAccount(db, backend, accountId, email, token, allowLogin, beforeWrite = async () => {}) {
    check(allowLogin, Boolean);
    const verified = await verifyEmailCredentialForAccount(accountId, email, token, beforeWrite);
    await beforeWrite();
    await Accounts.linkCredentialToAccount(db, backend, verified.credentialId, accountId, allowLogin);
    return verified.resumePath;
}

Meteor.methods({
  createAndEmailTokenForUser: async function (email, options) {
    // method for create user. Requests come from the client.
    // This method will create a user if it doesn't exist, otherwise it will generate a token.
    // It will always send an email to the user

    check(email, String);
    check(options, {
      resumePath: String,
      linking: Match.Optional({ allowLogin: Boolean }),
      rootUrl: String,
    });

    if (!Accounts.loginServices.email.isEnabled()) {
      throw new Meteor.Error(403, "Email login service is disabled.");
    }
    // Create user. result contains id and token.
    await createAndEmailTokenForUser(this.connection.sandstormDb, email, options, this.userId);
  },

  linkEmailCredentialToAccount: async function (email, token, allowLogin) {
    // Links the email credential with address `email` and login token `token` to the current
    // account.
    return linkEmailCredentialForAccount(this.connection.sandstormDb, this.connection.sandstormBackend, this.userId, email, token, allowLogin);
  },
});
