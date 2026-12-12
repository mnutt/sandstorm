import { Meteor } from "meteor/meteor";
import { Router } from "meteor/vlasky:galvanized-iron-router";

import Crypto from "crypto";
import Fs from "fs";
import { checkAuthAsync } from "/imports/server/auth";

import { SANDSTORM_LOGDIR } from "/imports/server/constants";
import {
  SystemLogDownloadTokens,
  SYSTEM_LOG_DOWNLOAD_TOKEN_VALIDITY_DURATION,
} from "/imports/server/admin/system-log-download-token";

const hashSessionId = function (sessionId) {
  return Crypto.createHash("sha256").update(sessionId).digest("base64");
};

Meteor.methods({
  async adminGetServerLogDownloadToken(setupToken) {
    await checkAuthAsync(this.connection.sandstormDb, this.userId, setupToken);

    const token = SystemLogDownloadTokens.issue();
    setTimeout(() => {
      SystemLogDownloadTokens.remove(token);
    }, SYSTEM_LOG_DOWNLOAD_TOKEN_VALIDITY_DURATION * 2);
    return token;
  },
});

Router.map(function () {
  this.route("adminDownloadServerLog", {
    where: "server",
    path: "/admin/status/server-log/:tokenId",
    action() {
      const token = this.params.tokenId;
      const response = this.response;
      const issueDate = SystemLogDownloadTokens.take(token);
      if (issueDate === null) {
        // Require download to start within 60 seconds of the adminGetServerLogDownloadToken
        // method being called.
        response.writeHead(404, { "Content-Type": "text/plain" });
        return response.end("Invalid server log download token.");
      }

      const logFilePath = SANDSTORM_LOGDIR + "/sandstorm.log";
      const fd = Fs.openSync(logFilePath, "r");
      const stats = Fs.fstatSync(fd);
      const initialSize = stats.size;
      const readStream = Fs.createReadStream(undefined, {
        fd: fd,
        start: 0,
        end: initialSize,
      });

      response.writeHead(200, {
        "Content-Length": initialSize,
        "Content-Type": "text/plain",
        "content-Disposition": "attachment;filename=\"sandstorm.log\"",
      });
      readStream.pipe(response);
    },
  });
});

Meteor.publish("systemStatus", async function () {
  // A pseudocollection containing the number of active grain sessions and unique
  // userIds associated with these sessions
  const db = this.connection.sandstormDb;
  if (!await db.isAdminById(this.userId)) {
    throw new Meteor.Error(403, "User must be admin to view system status.");
  }

  const users = new Map();
  const grains = new Map();
  const active = new Map();
  let counts = { activeUsers: 0, activeGrains: 0 };
  this.added("systemStatus", "globalStatus", counts);

  function adjust(index, id, delta) {
    if (!id) return;
    const count = (index.get(id) || 0) + delta;
    if (count) index.set(id, count);
    else index.delete(id);
  }

  // Expiration alone does not produce a Mongo change. Stop counting the
  // session at its lease deadline even if the iframe binding is retained.
  const update = (key, session) => {
    const previous = active.get(key);
    if (previous) {
      Meteor.clearTimeout(previous.timer);
      adjust(users, previous.userId, -1);
      adjust(grains, previous.grainId, -1);
      active.delete(key);
    }

    if (session && !session.denied && !session.rustPowerboxClosing) {
      const { userId, grainId, rustShellLeaseExpires } = session;
      const remaining = rustShellLeaseExpires - Date.now();
      if (!session.rustShellSession || remaining > 0) {
        const timer = session.rustShellSession
          ? Meteor.setTimeout(() => update(key), remaining) : undefined;
        active.set(key, { userId, grainId, timer });
        adjust(users, userId, 1);
        adjust(grains, grainId, 1);
      }
    }

    if (counts.activeUsers !== users.size || counts.activeGrains !== grains.size) {
      counts = { activeUsers: users.size, activeGrains: grains.size };
      this.changed("systemStatus", "globalStatus", counts);
    }
  };

  const record = session => update(hashSessionId(session._id), session);
  const handle = await db.collections.sessions.find({}, { fields: {
    userId: 1, grainId: 1, denied: 1, rustPowerboxClosing: 1,
    rustShellSession: 1, rustShellLeaseExpires: 1,
  } }).observeAsync({
    added: record,
    changed: record,
    removed: session => update(hashSessionId(session._id)),
  });
  this.onStop(() => {
    for (const { timer } of active.values()) Meteor.clearTimeout(timer);
    if (typeof handle === "function") handle();
    else handle.stop();
  });
  this.ready();
});

Meteor.publish("adminDemoUsers", async function () {
  // Publishes expiry information about demo accounts to admins, so demo users can be counted
  // clientside and reactively updated.
  const db = this.connection.sandstormDb;
  if (!await db.isAdminById(this.userId)) {
    throw new Meteor.Error(403, "User must be admin to view system status.");
  }

  return db.collections.users.find({
    expires: {
      $gt: new Date(),
    },
    loginCredentials: {
      $exists: true,
    },
  }, {
    expires: 1,
    loginCredentials: 1,
  });
});
