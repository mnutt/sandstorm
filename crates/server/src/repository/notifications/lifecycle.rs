//! Keep the callback secret recoverable between makeToken and registrar publication.
use super::{storage_error, wake_filter, Error, Repository, WakeLock};
use crate::repository::{
    cleanup_backend_id, cleanup_deadlines::DeadlineQueue, token_hash, CleanupPage,
};
use mongodb::{
    bson::{doc, DateTime, Document},
    ClientSession,
};

const PENDING: &str = "rustShellPendingWakeAcquires";
const ACQUIRE_TIMEOUT_MS: i64 = 5 * 60 * 1000;

fn db_error(error: mongodb::error::Error) -> Error {
    storage_error("wake.acquire")(error)
}

impl Repository {
    pub(in crate::repository) async fn stage_wake_acquire(
        &self,
        grain: &str,
        token: &str,
        row: &Document,
    ) -> Result<(), Error> {
        let wake = WakeLock::from_record(grain, token, row)?;
        crate::repository::writes::retry_aborted(|| async {
            let mut tx = self.db.client().start_session().await.map_err(db_error)?;
            tx.start_transaction().await.map_err(db_error)?;
            self.fence_wake_grain(&mut tx, grain).await?;
            let deadline = DateTime::now().timestamp_millis() + ACQUIRE_TIMEOUT_MS;
            self.db.collection::<Document>(PENDING).insert_one(doc! {
                "_id":crate::repository::token_hash(token), "grain":grain, "token":token, "id":i64::from(wake.id), "deadline": deadline
            }).session(&mut tx).await.map_err(db_error)?;
            self.db.collection::<Document>("apiTokens").insert_one(row).session(&mut tx).await.map_err(db_error)?;
            crate::repository::writes::commit_once_more_if_unknown(&mut tx).await
        }).await
    }

    // Serialize producer creation and holder saves against removal of that grain.
    pub(in crate::repository) async fn fence_wake_grain(
        &self,
        tx: &mut ClientSession,
        grain: &str,
    ) -> Result<(), Error> {
        let live = self
            .db
            .collection::<Document>("grains")
            .update_one(
                doc! {"_id":grain,"trashed":{"$exists":false},"suspended":{"$ne":true}},
                doc! {"$inc":{"wakeOwnershipRevision":1}},
            )
            .session(tx)
            .await
            .map_err(db_error)?;
        if live.matched_count == 0 {
            return Err(Error::GrainUnavailable);
        }
        Ok(())
    }

    pub(super) async fn clear_wake_acquire(
        &self,
        tx: &mut ClientSession,
        grain: &str,
        token: &str,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>(PENDING)
            .delete_one(doc! {"_id":crate::repository::token_hash(token),"grain":grain})
            .session(tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    async fn retire_staged_wake(
        &self,
        tx: &mut ClientSession,
        stage: &Document,
    ) -> Result<(), Error> {
        let wake: WakeLock = mongodb::bson::deserialize_from_document(stage.clone())
            .map_err(|_| Error::GrainUnavailable)?;
        self.clear_wake_acquire(tx, &wake.grain, &wake.token)
            .await?;
        self.db
            .collection::<Document>("apiTokens")
            .delete_one(wake_filter(&wake.grain, &wake.token))
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        self.queue_wake_release(tx, &wake).await
    }

    pub(crate) async fn expired_wake_acquire_page(
        &self,
        after: Option<&str>,
        cutoff: i64,
    ) -> Result<CleanupPage<WakeLock>, Error> {
        let page = DeadlineQueue::WakeAcquire
            .page(self, after, cutoff, doc! {"grain":1,"id":1,"token":1})
            .await?;
        Ok(page.filter_map(|row| {
            let key = row.get_str("_id").ok()?.to_owned();
            let wake: WakeLock = mongodb::bson::deserialize_from_document(row).ok()?;
            (cleanup_backend_id(&wake.grain)
                && !wake.token.is_empty()
                && token_hash(&wake.token) == key)
                .then_some(wake)
        }))
    }

    pub(crate) async fn next_wake_acquire_deadline(
        &self,
        cutoff: i64,
    ) -> Result<Option<i64>, Error> {
        DeadlineQueue::WakeAcquire.next(self, cutoff).await
    }

    pub(crate) async fn expire_wake_acquire(
        &self,
        wake: &WakeLock,
        cutoff: i64,
    ) -> Result<(), Error> {
        let mut tx = self.db.client().start_session().await.map_err(db_error)?;
        tx.start_transaction().await.map_err(db_error)?;
        // Publication and cleanup consume the same stage. Recheck its identity and
        // deadline before retracting the token produced by this acquisition.
        if let Some(stage) = self.db.collection::<Document>(PENDING)
            .find_one(doc! {"_id":token_hash(&wake.token),"grain":&wake.grain,"token":&wake.token,
                "id":i64::from(wake.id),"deadline":{"$lte":cutoff,"$type":["int","long"],"$not":{"$type":"array"}}})
            .session(&mut tx).await.map_err(db_error)?
        {
            self.retire_staged_wake(&mut tx, &stage).await?;
        }
        crate::repository::writes::commit_once_more_if_unknown(&mut tx).await
    }

    pub(in crate::repository) async fn retire_producer_wakes(
        &self,
        tx: &mut ClientSession,
        grain: &str,
    ) -> Result<(), Error> {
        let mut stages = self
            .db
            .collection::<Document>(PENDING)
            .find(doc! {"grain":grain})
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        while let Some(stage) = stages.next(&mut *tx).await.transpose().map_err(db_error)? {
            self.retire_staged_wake(tx, &stage).await?;
        }
        self.retire_ongoing_notices(tx, doc! {"grainId":grain})
            .await?;
        // Older interrupted registrations only retained a token hash. The
        // separately durable grain-deletion job retires their supervisor.
        self.db.collection::<Document>("apiTokens").delete_many(doc!{"grainId":grain,
            "owner":{"frontend":mongodb::bson::Bson::Null},"objectId.wakeLockNotification":{"$exists":true}
        }).session(tx).await.map_err(db_error)?;
        Ok(())
    }

    pub(in crate::repository) async fn retire_ongoing_notices(
        &self,
        tx: &mut ClientSession,
        mut filter: Document,
    ) -> Result<(), Error> {
        filter.insert("ongoing", doc! {"$type":"string"});
        let mut notices = self
            .db
            .collection::<Document>("notifications")
            .find(filter)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        while let Some(notice) = notices.next(&mut *tx).await.transpose().map_err(db_error)? {
            let id = notice.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
            self.remove_tokens(doc! {"frontendRef.notificationHandle":id}, tx)
                .await?;
            if let Some(wake) = self.release_notification_handle(tx, id, None).await? {
                self.queue_wake_release(tx, &wake).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{hash, test_replica::fixture, token_hash};
    use mongodb::bson::Bson;

    fn root(grain: &str, token: &str) -> Document {
        doc! {"_id":token_hash(token),"grainId":grain,"owner":{"frontend":Bson::Null},
        "objectId":{"wakeLockNotification":7}}
    }

    #[tokio::test]
    #[ignore = "owns a disposable MongoDB replica set"]
    async fn wake_lifecycle_reaps_only_interrupted_acquisitions() {
        let (_dir, _process, repo) = fixture().await;
        repo.db
            .collection::<Document>("grains")
            .insert_one(doc! {"_id":"producer","userId":"owner"})
            .await
            .unwrap();
        let stages = repo.db.collection::<Document>(PENDING);
        for token in ["lost", "shown", "released"] {
            repo.stage_wake_acquire("producer", token, &root("producer", token))
                .await
                .unwrap();
        }
        let cutoff = DateTime::now().timestamp_millis();
        assert!(
            repo.next_wake_acquire_deadline(cutoff)
                .await
                .unwrap()
                .unwrap()
                > cutoff
        );
        let mut msg = capnp::message::Builder::new_default();
        let caption =
            msg.init_root::<crate::sandstorm_capnp::util_capnp::localized_text::Builder>();
        repo.publish_wake_lock("producer", "shown", caption.into_reader())
            .await
            .unwrap();
        repo.release_wake_lock("producer", "released")
            .await
            .unwrap();
        assert_eq!(stages.count_documents(doc! {}).await.unwrap(), 1);
        stages
            .update_one(
                doc! {"_id":token_hash("lost")},
                doc! {"$set":{"deadline":0_i64}},
            )
            .await
            .unwrap();
        // A malformed expired stage must neither consume a healthy token nor hide it.
        stages
            .insert_one(
                doc! {"_id":"!bad","deadline":0_i64,"grain":"producer","token":"shown","id":7},
            )
            .await
            .unwrap();
        let page = repo.expired_wake_acquire_page(None, cutoff).await.unwrap();
        assert_eq!(page.jobs.len(), 1);
        repo.expire_wake_acquire(&page.jobs[0], cutoff)
            .await
            .unwrap();
        assert!(repo
            .expired_wake_acquire_page(None, cutoff)
            .await
            .unwrap()
            .jobs
            .is_empty());
        assert_eq!(
            repo.db
                .collection::<Document>("apiTokens")
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        let work = repo.db.collection::<Document>("rustShellWakeReleases");
        assert_eq!(
            work.count_documents(doc! {"token":"lost","grain":"producer","id":7})
                .await
                .unwrap(),
            1
        );
        assert!(repo
            .db
            .collection::<Document>("notifications")
            .find_one(doc! {"ongoing":"shown"})
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    #[ignore = "owns a disposable MongoDB replica set"]
    async fn wake_lifecycle_deletes_holders_and_producers() {
        let (_dir, _process, repo) = fixture().await;
        let now = DateTime::now();
        let cookie = hash("owner-session");
        repo.db
            .collection::<Document>("users")
            .insert_one(doc! {"_id":"owner","type":"account","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}})
            .await
            .unwrap();
        repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{
            "_id":hash(&cookie),"accountId":"owner","loginHash":"login","expires":now.timestamp_millis()+3600000}).await.unwrap();
        let grains = repo.db.collection::<Document>("grains");
        for id in ["first", "second", "producer"] {
            grains
                .insert_one(doc! {"_id":id,"userId":"owner","appId":"app"})
                .await
                .unwrap();
        }
        let notices = repo.db.collection::<Document>("notifications");
        let tokens = repo.db.collection::<Document>("apiTokens");
        for id in ["kept", "last", "producer-owned"] {
            tokens.insert_one(root("producer", id)).await.unwrap();
            notices
                .insert_one(doc! {"_id":id,"userId":"owner","grainId":"producer","ongoing":id})
                .await
                .unwrap();
        }
        for (holder, notice) in [
            ("first", "kept"),
            ("second", "kept"),
            ("first", "last"),
            ("second", "producer-owned"),
        ] {
            let grant = doc! {"_id":format!("{holder}-{notice}"),"owner":{"grain":{"grainId":holder}},"frontendRef":{"notificationHandle":notice}};
            repo.insert_checked_grant(&grant, None).await.unwrap();
        }
        // The last handle to one notice can be in a later deletion batch.
        let extra: Vec<_> = (0..129)
            .map(|index| {
                doc! {
                    "_id":format!("extra-{index}"), "owner":{"grain":{"grainId":"first"}},
                    "frontendRef":{"notificationHandle":"last"}
                }
            })
            .collect();
        tokens.insert_many(extra).await.unwrap();
        let jobs = repo.db.collection::<Document>("scheduledJobs");
        jobs.insert_many([
            doc! {"_id":"done","grainId":"first","state":"failed"},
            doc! {"_id":"live","grainId":"first","callback":"job-token"},
        ])
        .await
        .unwrap();
        tokens
            .insert_one(doc! {"_id":token_hash("job-token")})
            .await
            .unwrap();
        let work = repo.db.collection::<Document>("rustShellWakeReleases");
        grains
            .update_one(doc! {"_id":"first"}, doc! {"$set":{"trashed":now}})
            .await
            .unwrap();
        assert!(repo.remove_grain(&cookie, "first").await.unwrap().is_some());
        assert_eq!(work.count_documents(doc! {}).await.unwrap(), 1);
        assert_eq!(
            notices.count_documents(doc! {"_id":"kept"}).await.unwrap(),
            1
        );
        assert!(tokens
            .find_one(doc! {"_id":token_hash("job-token")})
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            jobs.count_documents(doc! {"grainId":"first"})
                .await
                .unwrap(),
            0
        );
        assert!(repo
            .insert_checked_grant(
                &doc! {"_id":"late","owner":{"grain":{"grainId":"first"}},
                "frontendRef":{"notificationHandle":"kept"}},
                None
            )
            .await
            .is_err());
        repo.stage_wake_acquire("producer", "interrupted", &root("producer", "interrupted"))
            .await
            .unwrap();

        repo.db
            .collection::<Document>("users")
            .insert_one(doc! {"_id":"purging","loginCredentials":[],"suspended":{"purging":true}})
            .await
            .unwrap();
        grains
            .update_one(doc! {"_id":"producer"}, doc! {"$set":{"userId":"purging"}})
            .await
            .unwrap();
        assert_eq!(
            repo.purge_next_grain("purging").await.unwrap(),
            crate::account_purge::GrainProgress::Queued
        );

        assert_eq!(notices.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(work.count_documents(doc! {}).await.unwrap(), 4);
    }
}
