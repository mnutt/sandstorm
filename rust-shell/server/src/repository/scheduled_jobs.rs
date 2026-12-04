//! Registration publishes the callback and its job in the same transaction.
use super::{storage_error, token_hash, writes, Error, Repository};
use crate::sandstorm_capnp::grain_capnp::{
    scheduled_job, SchedulingPeriod, MINIMUM_SCHEDULING_SLACK,
};
use mongodb::bson::{doc, oid::ObjectId, Bson, DateTime, Document};
use std::time::Duration;
use tokio::time::Instant;

const PERIODS: &[(SchedulingPeriod, &str, i64)] = &[
    (SchedulingPeriod::Hourly, "hourly", 1),
    (SchedulingPeriod::Daily, "daily", 24),
    (SchedulingPeriod::Weekly, "weekly", 7 * 24),
    (SchedulingPeriod::Monthly, "monthly", 30 * 24),
    (SchedulingPeriod::Annually, "yearly", 365 * 24),
];

pub(crate) struct JobRegistration {
    name: Document,
    period: Option<&'static str>,
    next: DateTime,
}

impl JobRegistration {
    pub(crate) fn read(job: scheduled_job::Reader<'_>) -> capnp::Result<Self> {
        let capnp::dynamic_value::Reader::Struct(name) = job.get_name()?.into() else {
            unreachable!()
        };
        let name = super::package_manifest::structure(name)?;
        let now = i128::from(DateTime::now().timestamp_millis()) * 1_000_000;
        let (start, window, period) = match job.get_schedule().which()? {
            scheduled_job::schedule::OneShot(one) => {
                let when = i128::from(one.get_when());
                if when < now {
                    return Err(capnp::Error::failed(
                        "Scheduled time is in the past.".into(),
                    ));
                }
                let slack = match one.get_slack() {
                    0 => ((when - now) / 8).max(MINIMUM_SCHEDULING_SLACK.into()),
                    ns if ns < MINIMUM_SCHEDULING_SLACK => {
                        return Err(capnp::Error::failed(
                            "Scheduling slack is below the minimum.".into(),
                        ));
                    }
                    ns => ns.into(),
                };
                (when, slack, None)
            }
            scheduled_job::schedule::Periodic(period) => {
                let period = period?;
                let &(_, name, hours) = PERIODS
                    .iter()
                    .find(|(p, _, _)| *p == period)
                    .ok_or_else(|| capnp::Error::failed("Unknown scheduling period.".into()))?;
                (now, i128::from(hours) * 3_600_000_000_000 / 2, Some(name))
            }
        };
        let random = getrandom::u64()
            .map_err(|_| capnp::Error::failed("Random source unavailable.".into()))?;
        let next = random_start(start, window, random);
        Ok(Self { name, period, next })
    }
}

fn random_start(start: i128, window: i128, random: u64) -> DateTime {
    let offset = (u128::from(random) * window as u128) >> 64;
    // Mongo stores whole milliseconds. Stay within both ends of the requested window.
    let earliest = (start + 999_999) / 1_000_000;
    DateTime::from_millis(earliest.max((start + offset as i128) / 1_000_000) as i64)
}

#[test]
fn one_shot_validates_explicit_slack() {
    let start = 5_000_001;
    let window = i128::from(MINIMUM_SCHEDULING_SLACK);
    assert_eq!(random_start(start, window, 0).timestamp_millis(), 6);
    let latest = i128::from(random_start(start, window, u64::MAX).timestamp_millis()) * 1_000_000;
    assert!((start..=start + window).contains(&latest));

    for (slack, ok) in [
        (0, true),
        (MINIMUM_SCHEDULING_SLACK - 1, false),
        (MINIMUM_SCHEDULING_SLACK, true),
    ] {
        let mut msg = capnp::message::Builder::new_default();
        let mut job = msg.init_root::<scheduled_job::Builder>();
        let mut one = job.reborrow().init_schedule().init_one_shot();
        one.set_when((DateTime::now().timestamp_millis() + 60_000) * 1_000_000);
        one.set_slack(slack);
        assert_eq!(JobRegistration::read(job.into_reader()).is_ok(), ok);
    }
}

pub(super) fn eligible_grain(grain: &str) -> Document {
    doc! {"_id":grain,"trashed":{"$exists":false},"suspended":{"$ne":true}}
}

impl Repository {
    pub(crate) async fn check_job_admission(&self, grain: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("grains")
            .find_one(eligible_grain(grain))
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("schedule.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        self.check_job_capacity(grain, None).await
    }

    async fn check_job_capacity(
        &self,
        grain: &str,
        tx: Option<&mut mongodb::ClientSession>,
    ) -> Result<(), Error> {
        // Meteor admits one more job when the grain has exactly fifty.
        const MAX_JOBS: u64 = 51;
        let jobs = self.db.collection::<Document>("scheduledJobs");
        let count = jobs
            .count_documents(doc! {"grainId":grain,"rustJobStopped":{"$ne":true}})
            .limit(MAX_JOBS);
        let used = match tx {
            Some(tx) => count.session(tx).await,
            None => count.await,
        }
        .map_err(storage_error("schedule.count"))?;
        if used >= MAX_JOBS {
            return Err(Error::Invalid(
                "The grain has reached its scheduled job limit.",
            ));
        }
        Ok(())
    }

    pub(crate) async fn register_job(
        &self,
        grain: &str,
        job: JobRegistration,
        stage: &str,
        token: &str,
    ) -> Result<(), Error> {
        let staged =
            doc! {"_id":token_hash(token),"owner":{"clientPowerboxOffer":{"sessionId":stage}}};
        let tokens = self.db.collection::<Document>("apiTokens");
        let jobs = self.db.collection::<Document>("scheduledJobs");
        let mut row = doc! {"_id":ObjectId::new().to_hex(),"grainId":grain,"name":job.name,
        "rustClaimableAt":job.next,"callback":token,"created":DateTime::now(),"nextPeriodStart":job.next};
        if let Some(period) = job.period {
            row.insert("period", period);
        }

        let result = writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("schedule.session"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("schedule.begin"))?;
            // Serialize admission against deletion and competing registrations. The
            // worker independently removes completed jobs, so count the actual rows.
            if self
                .db
                .collection::<Document>("grains")
                .update_one(eligible_grain(grain), doc! {"$inc":{"scheduleRevision":1}})
                .session(&mut tx)
                .await
                .map_err(storage_error("schedule.grain"))?
                .matched_count
                == 0
            {
                return Err(Error::GrainUnavailable);
            }
            self.check_job_capacity(grain, Some(&mut tx)).await?;
            if tokens
                .update_one(
                    staged.clone(),
                    doc! {"$set":{"owner":{"frontend":Bson::Null}}},
                )
                .session(&mut tx)
                .await
                .map_err(storage_error("schedule.callback"))?
                .matched_count
                != 1
            {
                return Err(Error::Invalid("Invalid scheduled callback."));
            }
            jobs.insert_one(&row)
                .session(&mut tx)
                .await
                .map_err(storage_error("schedule.insert"))?;
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await;
        if result.is_err() {
            // Also safe after an ambiguous commit: a published token has a different owner.
            if let Err(error) = tokens.delete_one(staged).await {
                eprintln!(
                    "Rust shell: staged callback cleanup failed: {:?}",
                    storage_error("schedule.discard")(error)
                );
            }
        }
        result
    }
}

pub(crate) enum JobOutcome {
    Ran { cancel: bool },
    Disconnected,
    Failed(&'static str),
}

pub(crate) struct JobRun {
    row: Document,
    lease: ObjectId,
    pub(crate) deadline: Instant,
}

impl JobRun {
    fn claim_filter(&self) -> Document {
        doc! {"_id":self.row.get("_id").cloned(), "rustJobLease":self.lease,
        "$expr":{"$gt":["$rustClaimableAt","$$NOW"]}}
    }

    pub(crate) fn grain(&self) -> Result<&str, Error> {
        self.row
            .get_str("grainId")
            .map_err(|_| Error::GrainUnavailable)
    }

    pub(crate) fn callback(&self) -> Result<&str, Error> {
        self.row
            .get_str("callback")
            .map_err(|_| Error::GrainUnavailable)
    }

    pub(crate) fn exhausted(&self) -> bool {
        // Initial execution plus at most five retries, including process loss.
        self.row.get_i32("rustJobAttempts").unwrap_or(i32::MAX) > 6
    }

    pub(crate) fn next_deadline() -> Instant {
        Instant::now() + Duration::from_millis(LEASE_MS as u64)
    }
}

const LEASE_MS: i64 = 180_000;
const DUE_INDEX: &str = "rust_scheduled_claimable";
fn live_heartbeat() -> Document {
    doc! {"lastKeepAlive":"$$NOW","rustClaimableAt":{"$add":["$$NOW",LEASE_MS]}}
}

fn due_jobs() -> Document {
    // Keep the literal bound for the sparse queue index. The server-time bound
    // prevents a fast worker clock from reclaiming another worker's live lease.
    doc! {"rustClaimableAt":{"$lte":DateTime::now()},"$expr":{"$lte":["$rustClaimableAt","$$NOW"]}}
}

fn heartbeat(now: DateTime) -> Document {
    doc! {"lastKeepAlive":now,"rustClaimableAt":DateTime::from_millis(now.timestamp_millis() + LEASE_MS)}
}

impl Repository {
    // Both the Meteor worker and earlier bundles persist nextPeriodStart and lastKeepAlive.
    // Initialize only missing queue keys, so restarting cannot shorten a live lease.
    pub(crate) async fn prepare_job_queue(&self) -> Result<(), Error> {
        let jobs = self.db.collection::<Document>("scheduledJobs");
        jobs.update_many(doc! {"rustClaimableAt":{"$exists":false},"rustJobStopped":{"$ne":true},
            "nextPeriodStart":{"$type":"date"},"callback":{"$type":"string"},"grainId":{"$type":"string"}},
            vec![doc! {"$set":{"rustClaimableAt":{"$max":["$nextPeriodStart",
                {"$add":["$lastKeepAlive",LEASE_MS]}]},
                "rustJobAttempts":{"$ifNull":["$rustJobAttempts",{"$ifNull":["$retries",0]}]}}}])
            .await.map_err(storage_error("schedule.prepare"))?;
        let stopped = doc! {"rustJobStopped":true,"callback":{"$type":"string"}};
        while let Some(row) = jobs
            .find_one(stopped.clone())
            .projection(doc! {"callback":1})
            .await
            .map_err(storage_error("schedule.stopped"))?
        {
            let mut filter = row.clone();
            filter.insert("rustJobStopped", true);
            self.retire_job(
                filter,
                row.get_str("callback").map_err(|_| Error::Unavailable)?,
                Some(doc! {"$unset":{"callback":1,"rustClaimableAt":1}}),
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn claim_due_job(
        &self,
        saturated_grains: &[&str],
    ) -> Result<Option<JobRun>, Error> {
        let lease = ObjectId::new();
        let deadline = JobRun::next_deadline();
        let mut claim = live_heartbeat();
        claim.insert(
            "rustJobAttempts",
            doc! {"$add":[{"$ifNull":["$rustJobAttempts",0]},1]},
        );
        claim.insert("rustJobLease", lease);
        let mut filter = due_jobs();
        if !saturated_grains.is_empty() {
            filter.insert("grainId", doc! {"$nin": saturated_grains.to_vec()});
        }
        let row = self
            .db
            .collection::<Document>("scheduledJobs")
            .find_one_and_update(filter, vec![doc! {"$set":claim}])
            .hint(mongodb::options::Hint::Name(DUE_INDEX.to_owned()))
            .sort(doc! {"rustClaimableAt":1})
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .map_err(storage_error("schedule.claim"))?;
        Ok(row.map(|row| JobRun {
            row,
            lease,
            deadline,
        }))
    }

    pub(crate) async fn renew_job(&self, run: &JobRun) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<Document>("scheduledJobs")
            .update_one(run.claim_filter(), vec![doc! {"$set":live_heartbeat()}])
            .await
            .map_err(storage_error("schedule.renew"))?
            .matched_count
            == 1)
    }

    pub(crate) async fn finish_job(&self, run: &JobRun, outcome: JobOutcome) -> Result<(), Error> {
        let jobs = self.db.collection::<Document>("scheduledJobs");
        let period = run.row.get_str("period").ok();
        if matches!(outcome, JobOutcome::Ran {cancel} if cancel || period.is_none()) {
            return self
                .retire_job(run.claim_filter(), run.callback()?, None)
                .await;
        }

        let now = DateTime::now();
        let mut set = Document::new();
        let mut unset = doc! {"rustJobLease":1};
        if matches!(outcome, JobOutcome::Disconnected) && !run.exhausted() {
            // Wait until the stale-heartbeat interval before another attempt.
            set = heartbeat(now);
        } else {
            unset.extend(doc! {"lastKeepAlive":1,"rustJobAttempts":1});
            match outcome {
                JobOutcome::Ran { .. } => {
                    unset.insert("previousError", 1);
                }
                JobOutcome::Disconnected => {
                    set.insert("previousError",doc! {"finished":now,"type":"disconnected","message":"Scheduled callback retry limit reached."});
                }
                JobOutcome::Failed(kind) => {
                    set.insert(
                        "previousError",
                        doc! {"finished":now,"type":kind,"message":"Scheduled callback failed."},
                    );
                }
            }
            if let Some(&(_, _, hours)) = PERIODS.iter().find(|(_, name, _)| Some(*name) == period)
            {
                let interval = hours * 3_600_000;
                let start = run
                    .row
                    .get_datetime("nextPeriodStart")
                    .map_err(|_| Error::Unavailable)?
                    .timestamp_millis();
                let elapsed = now.timestamp_millis().saturating_sub(start).max(0);
                let next = DateTime::from_millis(
                    now.timestamp_millis().max(start) + interval - elapsed % interval,
                );
                set.insert("nextPeriodStart", next);
                set.insert("rustClaimableAt", next);
            } else {
                set.insert("rustJobStopped", true);
                unset.extend(doc! {"callback":1,"rustClaimableAt":1});
                return self
                    .retire_job(
                        run.claim_filter(),
                        run.callback()?,
                        Some(doc! {"$set":set,"$unset":unset}),
                    )
                    .await;
            }
        }
        jobs.update_one(run.claim_filter(), doc! {"$set":set,"$unset":unset})
            .await
            .map_err(storage_error("schedule.finish"))?;
        Ok(())
    }
    // Release the frontend-owned callback only if this transaction wins the job update.
    async fn retire_job(
        &self,
        filter: Document,
        token: &str,
        history: Option<Document>,
    ) -> Result<(), Error> {
        let jobs = self.db.collection::<Document>("scheduledJobs");
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("schedule.session"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("schedule.begin"))?;
            let won = match &history {
                Some(update) => {
                    jobs.update_one(filter.clone(), update.clone())
                        .session(&mut tx)
                        .await
                        .map_err(storage_error("schedule.complete"))?
                        .matched_count
                }
                None => {
                    jobs.delete_one(filter.clone())
                        .session(&mut tx)
                        .await
                        .map_err(storage_error("schedule.complete"))?
                        .deleted_count
                }
            };
            if won == 1 {
                self.remove_tokens(
                    doc! {"_id":token_hash(token),"owner":{"frontend":Bson::Null}},
                    &mut tx,
                )
                .await?;
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}

#[cfg(test)]
mod tests;
