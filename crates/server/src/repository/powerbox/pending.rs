//! Provider TTL deletion can precede the cleanup worker. Retain the result hash
//! until delivery or revocation commits, independently of the provider row.
use super::*;
use futures::TryStreamExt;

pub(super) const COLLECTION: &str = "rustShellPendingPowerboxResults";
const BATCH: i64 = 32;

impl Repository {
    pub(in crate::repository) async fn close_previous_native_batch(&self) -> Result<bool, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("powerbox.reset"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("powerbox.reset"))?;
        let rows: Vec<Document> = self
            .db
            .collection::<Document>("sessions")
            // A loaded browser may reconnect after restart. Its existing TTL still
            // bounds recovery. Always retire providers and unfinished opens.
            .find(doc! {"rustNativeExpiresAt":{"$exists":true}, "$or":[
                {"rustResume":{"$exists":false}}, {"rustEverLoaded":{"$ne":true}},
                {"rustNativeExpiresAt":{"$lte":DateTime::now()}}, {"powerboxRequest":{"$exists":true}}
            ]})
            .projection(doc! {"_id":1})
            .limit(BATCH)
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.reset"))?
            .stream(&mut tx)
            .try_collect()
            .await
            .map_err(storage_error("powerbox.reset"))?;
        let ids: Vec<_> = rows
            .into_iter()
            .filter_map(|mut row| row.remove("_id"))
            .collect();
        if !ids.is_empty() {
            // delete_views revokes even results published before cleanup records existed.
            self.delete_views(&mut tx, doc! {"_id":{"$in":&ids}})
                .await?;
        }
        writes::commit_once_more_if_unknown(&mut tx).await?;
        Ok(ids.len() == BATCH as usize)
    }

    pub(super) async fn forget_pending_result(
        &self,
        tx: &mut ClientSession,
        id: &str,
        provider: &str,
        requester: &str,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>(COLLECTION)
            .delete_one(doc! {"_id":id,"provider":provider,"requester":requester})
            .session(tx)
            .await
            .map_err(storage_error("powerbox.forget_result"))?;
        Ok(())
    }

    pub(crate) async fn pending_powerbox_page(
        &self,
        after: Option<&str>,
        cutoff: i64,
    ) -> Result<crate::repository::CleanupPage<String>, Error> {
        let page = crate::repository::cleanup_deadlines::DeadlineQueue::Powerbox
            .page(self, after, cutoff, doc! {"provider":1,"requester":1})
            .await?;
        Ok(page.filter_map(|row| {
            let id = row.get_str("_id").ok()?;
            if id.is_empty()
                || row.get_str("provider").ok()?.is_empty()
                || row.get_str("requester").ok()?.is_empty()
            {
                return None;
            }
            Some(id.to_owned())
        }))
    }

    pub(crate) async fn next_powerbox_deadline(&self, cutoff: i64) -> Result<Option<i64>, Error> {
        crate::repository::cleanup_deadlines::DeadlineQueue::Powerbox
            .next(self, cutoff)
            .await
    }

    pub(crate) async fn reconcile_powerbox_result(&self, id: &str) -> Result<(), Error> {
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("powerbox.reconcile"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("powerbox.reconcile"))?;
            let now = DateTime::now().timestamp_millis();
            let queue = self.db.collection::<Document>(COLLECTION);
            let Some(job) = queue
                .find_one(doc! {"_id":id,"checkAt":{"$lte":now}})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.reconcile"))?
            else {
                return Ok(());
            };
            let requester = job.get_str("requester").map_err(|_| Error::Unavailable)?;
            let provider = job.get_str("provider").map_err(|_| Error::Unavailable)?;
            let sessions = self.db.collection::<Document>("sessions");
            let row = sessions
                .find_one(doc! {"_id":provider,"powerboxRequest.requestingSession":requester})
                .projection(doc! {"rustShellLeaseExpires":1,"powerboxView.fulfill.token":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.reconcile"))?;
            let pending = row.filter(|row| {
                at(row, "powerboxView.fulfill.token")
                    .and_then(Bson::as_str)
                    .is_some_and(|token| token_hash(token) == id)
            });
            if let Some(row) = pending {
                let until = super::super::presentation::millis(row.get("rustShellLeaseExpires"))
                    .unwrap_or(0);
                if until > now {
                    queue
                        .update_one(doc! {"_id":id}, doc! {"$set":{"checkAt":until}})
                        .session(&mut tx)
                        .await
                        .map_err(storage_error("powerbox.defer_result"))?;
                    return writes::commit_once_more_if_unknown(&mut tx).await;
                }
                sessions
                    .delete_one(doc! {"_id":provider})
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("powerbox.expire_provider"))?;
            }
            self.remove_tokens(
                doc! {"_id":id,"owner.clientPowerboxRequest.sessionId":requester},
                &mut tx,
            )
            .await?;
            self.forget_pending_result(&mut tx, id, provider, requester)
                .await?;
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn restart_and_expiry_release_only_undelivered_results() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let sessions = repo.db.collection::<Document>("sessions");
        let tokens = repo.db.collection::<Document>("apiTokens");
        let queue = repo.db.collection::<Document>(COLLECTION);
        let future = DateTime::now().timestamp_millis() + 600_000;
        for key in ["legacy", "delivered", "missing", "renewed", "transferred"] {
            let owner = if key == "transferred" {
                "other"
            } else {
                "requester"
            };
            tokens.insert_one(doc! {"_id":token_hash(key),"owner":{"clientPowerboxRequest":{"sessionId":owner}}}).await.unwrap();
        }
        sessions.insert_one(doc! {"_id":"legacy","rustNativeExpiresAt":DateTime::from_millis(future),
            "powerboxView":{"fulfill":{"token":"legacy"}},"powerboxRequest":{"requestingSession":"requester"}}).await.unwrap();
        sessions.insert_one(doc! {"_id":"bridge"}).await.unwrap();
        repo.end_previous_native_sessions().await.unwrap();
        assert!(tokens
            .find_one(doc! {"_id":token_hash("legacy")})
            .await
            .unwrap()
            .is_none());
        assert!(sessions
            .find_one(doc! {"_id":"bridge"})
            .await
            .unwrap()
            .is_some());

        // Once TTL removes a provider, only its durable marker identifies the
        // undelivered result. A completed delivery has already cleared its marker.
        for key in ["missing", "renewed", "transferred"] {
            queue.insert_one(doc! {"_id":token_hash(key),"provider":key,"requester":"requester","checkAt":0_i64}).await.unwrap();
        }
        sessions.insert_one(doc! {"_id":"renewed","rustShellLeaseExpires":future,
            "powerboxView":{"fulfill":{"token":"renewed"}},"powerboxRequest":{"requestingSession":"requester"}}).await.unwrap();
        repo.db
            .client()
            .database("admin")
            .run_command(doc! {"setParameter":1,"ttlMonitorSleepSecs":1})
            .await
            .unwrap();
        sessions.insert_one(doc! {"_id":"missing","rustNativeExpiresAt":DateTime::from_millis(0),
            "powerboxView":{"fulfill":{"token":"missing"}},"powerboxRequest":{"requestingSession":"requester"}}).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while sessions
                .find_one(doc! {"_id":"missing"})
                .await
                .unwrap()
                .is_some()
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let due = repo
            .pending_powerbox_page(None, DateTime::now().timestamp_millis())
            .await
            .unwrap()
            .jobs;
        assert_eq!(due.len(), 3);
        for id in due {
            repo.reconcile_powerbox_result(&id).await.unwrap();
        }
        assert_eq!(
            repo.next_powerbox_deadline(DateTime::now().timestamp_millis())
                .await
                .unwrap(),
            Some(future)
        );
        assert!(tokens
            .find_one(doc! {"_id":token_hash("missing")})
            .await
            .unwrap()
            .is_none());
        for key in ["renewed", "transferred", "delivered"] {
            assert!(tokens
                .find_one(doc! {"_id":token_hash(key)})
                .await
                .unwrap()
                .is_some());
        }
        sessions
            .update_one(
                doc! {"_id":"renewed"},
                doc! {"$set":{"rustShellLeaseExpires":0_i64}},
            )
            .await
            .unwrap();
        queue
            .update_one(
                doc! {"_id":token_hash("renewed")},
                doc! {"$set":{"checkAt":0_i64}},
            )
            .await
            .unwrap();
        repo.reconcile_powerbox_result(&token_hash("renewed"))
            .await
            .unwrap();
        assert!(tokens
            .find_one(doc! {"_id":token_hash("renewed")})
            .await
            .unwrap()
            .is_none());
        assert!(sessions
            .find_one(doc! {"_id":"renewed"})
            .await
            .unwrap()
            .is_none());
        assert_eq!(queue.count_documents(doc! {}).await.unwrap(), 0);
    }
}
