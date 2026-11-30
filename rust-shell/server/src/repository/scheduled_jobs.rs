//! Registration publishes the callback and its job in the same transaction.
use super::{storage_error, token_hash, writes, Error, Repository};
use crate::sandstorm_capnp::grain_capnp::{
    scheduled_job, SchedulingPeriod, MINIMUM_SCHEDULING_SLACK,
};
use mongodb::bson::{doc, oid::ObjectId, Bson, DateTime, Document};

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
                    0 => (when - now) / 8,
                    ns => ns.into(),
                };
                (when, slack.max(MINIMUM_SCHEDULING_SLACK.into()), None)
            }
            scheduled_job::schedule::Periodic(period) => {
                let (name, hours) = match period? {
                    SchedulingPeriod::Hourly => ("hourly", 1),
                    SchedulingPeriod::Daily => ("daily", 24),
                    SchedulingPeriod::Weekly => ("weekly", 168),
                    SchedulingPeriod::Monthly => ("monthly", 30 * 24),
                    SchedulingPeriod::Annually => ("yearly", 365 * 24),
                };
                (now, i128::from(hours) * 3_600_000_000_000 / 2, Some(name))
            }
        };
        let random = getrandom::u64()
            .map_err(|_| capnp::Error::failed("Random source unavailable.".into()))?;
        let offset = (u128::from(random) * window as u128) >> 64;
        let next = DateTime::from_millis(((start + offset as i128) / 1_000_000) as i64);
        Ok(Self { name, period, next })
    }
}

fn eligible_grain(grain: &str) -> Document {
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
        let count = jobs.count_documents(doc! {"grainId":grain}).limit(MAX_JOBS);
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
        "callback":token,"created":DateTime::now(),"nextPeriodStart":job.next};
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
