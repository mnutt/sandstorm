// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2017 Sandstorm Development Group, Inc. and contributors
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

import { fetchApiToken } from "/imports/server/persistent";
import Capnp from "/imports/server/capnp";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";

const ScheduledJob = Capnp.importSystem("sandstorm/grain.capnp").ScheduledJob;
const SystemPersistent = Capnp.importSystem("sandstorm/supervisor.capnp").SystemPersistent;

const MINIMUM_SCHEDULING_SLACK_NANO = Capnp.importSystem("sandstorm/grain.capnp").minimumSchedulingSlack;
const MINIMUM_SCHEDULING_SLACK_MILLIS = MINIMUM_SCHEDULING_SLACK_NANO / 1e6;

// SandstormApi.schedule() must not report success until the job is stored.
export const scheduleOneShot = async (db, grainId, name, callback, when, slack) => {
  const { sturdyRef } = await callback.castAs(SystemPersistent).save({ frontend: null });
  await db.addOneShotScheduledJob(grainId, name, sturdyRef.toString("utf8"), when, slack);
};

export const schedulePeriodic = async (db, grainId, name, callback, period) => {
  const { sturdyRef } = await callback.castAs(SystemPersistent).save({ frontend: null });
  await db.addPeriodicScheduledJob(grainId, name, sturdyRef.toString("utf8"), period);
};

const KEEP_ALIVE_INTERVAL_MILLIS = 60 * 1000;
const MAX_DISCONNECTED_RETRIES = 5;

// Only periodic jobs have a next period in which to record a previous error.
async function finishOccurrence(db, job, error) {
  if (job.period === undefined) {
    if (error) console.error("One-shot scheduled job failed:", job._id, error);
    await db.deleteScheduledJob(job._id, job.runNumber);
  } else {
    await db.recordScheduledJobRan(job, error);
  }
}

function handleCallbackError(db, job, error) {
  if (error.kjType === "disconnected" && job.retries < MAX_DISCONNECTED_RETRIES) {
    return db.scheduledJobIncrementRetries(job);
  }

  return finishOccurrence(db, job, {
    finished: new Date(),
    type: error.kjType || "failed",
    message: error.toString().slice(0, 200), // cap length to prevent grain from spamming the db
  });
}

async function runJob(db, candidate, nowMillis) {
  // Fetch before claiming so a temporary lookup failure leaves the job ready.
  const exhausted = (candidate.retries || 0) + (candidate.lastKeepAlive ? 1 : 0) >
      MAX_DISCONNECTED_RETRIES;
  let token;
  if (!exhausted) {
    token = await fetchApiToken(db, candidate.callback);
    if (!token) throw new Error("Could not find scheduled callback");
  }

  const job = await db.claimScheduledJob(candidate, new Date(Math.max(nowMillis, Date.now())));
  if (!job) return;
  if (exhausted) {
    return finishOccurrence(db, job, {
      finished: candidate.lastKeepAlive || new Date(),
      type: "disconnected",
      message: "MAX_DISCONNECTED_RETRIES exceeded",
    });
  }

  // Renew while restoring the callback too. A slow grain start can span polls.
  let callback;
  const interval = Meteor.setInterval(async () => {
    try {
      if (await db.updateScheduledJobKeepAlive(job) && callback) {
        await globalThis.globalBackend.useGrain(job.grainId, supervisor => supervisor.keepAlive());
      }
    } catch (err) {
      console.error("Failed updating scheduled-job keepAlive:", err);
    }
  }, KEEP_ALIVE_INTERVAL_MILLIS);

  let result;
  try {
    try {
      const restored = await globalThis.restoreInternal(
          db, job.callback, { frontend: null }, [], token);
      callback = restored.cap.castAs(ScheduledJob.Callback);
    } catch (err) {
      return handleCallbackError(db, job, err);
    }

    // The worker may have been suspended during restoration. Renew only if
    // we still own the run. Database errors here are not callback failures.
    if (!await db.updateScheduledJobKeepAlive(job)) return;
    try {
      result = await callback.run();
    } catch (err) {
      return handleCallbackError(db, job, err);
    }
  } finally {
    Meteor.clearInterval(interval);
  }

  if (result.cancelFutureRuns) return db.deleteScheduledJob(job._id, job.runNumber);
  return finishOccurrence(db, job);
}

export const runDueJobs = async (nowMillis) => {
  const db = globalDb;
  const staleKeepAlive = new Date(nowMillis - 3 * KEEP_ALIVE_INTERVAL_MILLIS);
  const jobs = await db.getReadyScheduledJobs(nowMillis, staleKeepAlive);

  // One unavailable callback or failed write must not prevent unrelated jobs
  // from running, or cause this poll to return while other jobs are active.
  await Promise.all(jobs.map(async job => {
    try {
      await runJob(db, job, nowMillis);
    } catch (err) {
      console.error("Error while scheduling job:", job._id, err);
    }
  }));
};

SandstormDb.periodicCleanup(MINIMUM_SCHEDULING_SLACK_MILLIS, () => {
  runDueJobs(Date.now()).catch((err) => {
    console.error("Error while running scheduled jobs:", err);
  });
});

Meteor.publish("scheduledJobs", async function() {
  // Returns info about all jobs for grains owned by the current user.
  if(!this.userId) {
    return [];
  }
  const db = globalDb;
  const sub = this;
  const publishedIds = new Set();
  const cursor = db.collections.scheduledJobs.find({}, {
    _id: 1,
    grainId: 1,
    name: 1,
    created: 1,
    period: 1,
    nextPeriodStart: 1,
    previousError: 1,
  });

  const shouldPublish = async (job) => {
    if (await db.isAdminById(sub.userId)) return true;
    const grain = await db.collections.grains.findOneAsync({ _id: job.grainId }, { fields: { userId: 1 } });
    return !!grain && grain.userId === sub.userId;
  };

  const publishInitialAndReady = async () => {
    const initialJobs = await cursor.fetchAsync();
    for (const job of initialJobs) {
      if (await shouldPublish(job)) {
        sub.added("scheduledJobs", job._id, job);
        publishedIds.add(job._id);
      }
    }

    sub.ready();
  };

  publishInitialAndReady().catch((err) => {
    console.error("Failed initializing scheduledJobs publication:", err);
  });

  const handle = await cursor.observeAsync({
    added(job) {
      if (publishedIds.has(job._id)) return;
      shouldPublish(job).then((ok) => {
        if (ok && !publishedIds.has(job._id)) {
          sub.added("scheduledJobs", job._id, job);
          publishedIds.add(job._id);
        }
      }).catch((err) => {
        console.error("scheduledJobs added handler failed:", err);
      });
    },

    changed(newJob) {
      shouldPublish(newJob).then((ok) => {
        const isPublished = publishedIds.has(newJob._id);
        if (ok) {
          if (isPublished) {
            sub.changed("scheduledJobs", newJob._id, newJob);
          } else {
            sub.added("scheduledJobs", newJob._id, newJob);
            publishedIds.add(newJob._id);
          }
        } else if (isPublished) {
          sub.removed("scheduledJobs", newJob._id);
          publishedIds.delete(newJob._id);
        }
      }).catch((err) => {
        console.error("scheduledJobs changed handler failed:", err);
      });
    },

    removed(job) {
      if (publishedIds.has(job._id)) {
        sub.removed("scheduledJobs", job._id);
        publishedIds.delete(job._id);
      }
    },
  });

  this.onStop(() => {
    Promise.resolve(handle).then((h) => {
      if (typeof h === "function") { h(); } else if (h && typeof h.stop === "function") h.stop();
    }).catch((err) => {
      console.error("Failed stopping scheduledJobs observer:", err);
    });
  });
});
