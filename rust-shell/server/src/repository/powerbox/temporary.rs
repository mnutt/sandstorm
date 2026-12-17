//! Request and offer seals are temporary, including saves abandoned before publication.
use super::*;
use futures::TryStreamExt;

const BATCH: i64 = 64;

pub(super) fn cutoff() -> DateTime {
    DateTime::from_millis(DateTime::now().timestamp_millis() - 10 * 60 * 1000)
}

pub(in crate::repository) fn owners() -> Document {
    doc! {"$or":[{"owner.clientPowerboxRequest":{"$exists":true}},{"owner.clientPowerboxOffer":{"$exists":true}}]}
}

impl Repository {
    pub(crate) async fn expire_temporary_powerbox_grants(&self) -> Result<(), Error> {
        let mut expired = owners();
        expired.insert("created", doc! {"$lte":cutoff()});
        let err = |e| storage_error("powerbox.scan_temporary")(e);
        let mut cursor = self
            .db
            .collection::<Document>("apiTokens")
            .find(expired.clone())
            .sort(doc! {"created":1})
            .projection(doc! {"_id":1})
            .batch_size(BATCH as u32)
            .await
            .map_err(err)?;
        let mut ids = Vec::with_capacity(BATCH as usize);
        let mut failed_hook = false;
        loop {
            while ids.len() < BATCH as usize {
                let Some(mut row) = cursor.try_next().await.map_err(err)? else {
                    break;
                };
                ids.push(row.remove("_id").ok_or(Error::Unavailable)?);
            }
            if ids.is_empty() {
                break;
            }
            let mut query = expired.clone();
            query.insert("_id", doc! {"$in":&ids});
            if let Err(error) = writes::retry_aborted(|| self.expire_temporary_batch(&query)).await
            {
                if !matches!(error, Error::GrainUnavailable) {
                    return Err(error);
                }
                // A malformed ongoing notice must keep its token and cleanup
                // obligation, without blocking unrelated expirations behind it.
                for id in &ids {
                    query.insert("_id", id.clone());
                    match writes::retry_aborted(|| self.expire_temporary_batch(&query)).await {
                        Err(Error::GrainUnavailable) => failed_hook = true,
                        result => result?,
                    }
                }
            }
            ids.clear();
        }
        if failed_hook {
            Err(Error::GrainUnavailable)
        } else {
            Ok(())
        }
    }

    async fn expire_temporary_batch(&self, expired: &Document) -> Result<(), Error> {
        let err = |e| storage_error("powerbox.expire_temporary")(e);
        let mut tx = self.db.client().start_session().await.map_err(err)?;
        tx.start_transaction().await.map_err(err)?;
        let rows: Vec<_> = self
            .db
            .collection::<Document>("apiTokens")
            .find(expired.clone())
            .projection(doc! {"owner":1,"frontendRef.notificationHandle":1})
            .session(&mut tx)
            .await
            .map_err(err)?
            .stream(&mut tx)
            .try_collect()
            .await
            .map_err(err)?;
        let ids: Vec<_> = rows.iter().filter_map(|r| r.get("_id").cloned()).collect();
        // A concurrent transfer writes the same row and forces a transaction retry.
        self.remove_tokens(doc! {"_id":{"$in":ids}}, &mut tx)
            .await?;
        let notices: std::collections::BTreeSet<_> = rows
            .iter()
            .filter(|r| at(r, "owner.clientPowerboxOffer").is_some())
            .filter_map(|r| at(r, "frontendRef.notificationHandle").and_then(Bson::as_str))
            .collect();
        for key in notices {
            if let Some(wake) = self.release_notification_handle(&mut tx, key, None).await? {
                self.queue_wake_release(&mut tx, &wake).await?;
            }
        }
        writes::commit_once_more_if_unknown(&mut tx).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::test_replica::fixture;

    #[tokio::test]
    #[ignore = "owns isolated mongod replica set"]
    async fn temporary_claim_deadline_and_resource_cleanup() {
        let (_dir, _mongo, repo) = fixture().await;
        let tokens = repo.db.collection::<Document>("apiTokens");
        let notices = repo.db.collection::<Document>("notifications");
        let request = doc! {"clientPowerboxRequest":{"sessionId":"source"}};
        let offer = doc! {"clientPowerboxOffer":{"sessionId":"abandoned"}};
        let durable = doc! {"grain":{"grainId":"app"}};
        let expired = cutoff();
        let now = DateTime::now();
        for (raw, owner, created, notice) in [
            ("old-request", &request, expired, "keep-request"),
            ("new-request", &request, now, "keep-request"),
            ("old-offer", &offer, expired, "released"),
            ("second-offer", &offer, expired, "released"),
            ("sibling-offer", &offer, expired, "keep-sibling"),
            ("new-offer", &offer, now, "keep-fresh"),
            ("durable", &durable, expired, "keep-sibling"),
        ] {
            tokens
                .insert_one(doc! {"_id":token_hash(raw),"owner":owner,"created":created,
                "frontendRef":{"notificationHandle":notice},"hasApiHost":true})
                .await
                .unwrap();
        }
        let hosts = repo.db.collection::<Document>("apiHosts");
        for raw in ["old-request", "new-request"] {
            hosts
                .insert_one(doc! {"hash2":token_hash(&token_hash(raw))})
                .await
                .unwrap();
        }
        for key in ["keep-request", "keep-sibling", "keep-fresh"] {
            notices.insert_one(doc! {"_id":key}).await.unwrap();
        }
        notices
            .insert_one(doc! {"_id":"released","grainId":"app","ongoing":"wake"})
            .await
            .unwrap();
        tokens
            .insert_one(
                doc! {"_id":token_hash("wake"),"owner":{"frontend":Bson::Null},
                "grainId":"app","objectId":{"wakeLockNotification":12}},
            )
            .await
            .unwrap();
        let requirement = doc! {"tokenValid":"source"};
        let claim = |secret| repo.claim_powerbox("source", "app", secret, &requirement);
        assert!(matches!(
            Box::pin(claim("old-request")).await,
            Err(Error::GrainUnavailable)
        ));
        assert!(matches!(
            Box::pin(claim("new-request")).await,
            Ok(Claim::NotificationHandle(_))
        ));
        repo.expire_temporary_powerbox_grants().await.unwrap();
        repo.expire_temporary_powerbox_grants().await.unwrap();
        assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 3);
        assert_eq!(hosts.count_documents(doc! {}).await.unwrap(), 1);
        assert_eq!(notices.count_documents(doc! {}).await.unwrap(), 3);
        assert!(notices
            .find_one(doc! {"_id":"released"})
            .await
            .unwrap()
            .is_none());
        assert_eq!(repo.pending_wake_releases().await.unwrap().len(), 1);
        // A malformed final-release obligation remains durable; other batches still drain.
        notices
            .insert_one(doc! {"_id":"broken","ongoing":true})
            .await
            .unwrap();
        tokens
            .insert_one(doc! {"_id":"poison","owner":&offer,"created":expired,
            "frontendRef":{"notificationHandle":"broken"}})
            .await
            .unwrap();
        tokens
            .insert_many(
                (0..BATCH + 1)
                    .map(|i| doc! {"_id":format!("orphan-{i}"),"owner":&offer,"created":expired}),
            )
            .await
            .unwrap();
        assert_eq!(
            repo.expire_temporary_powerbox_grants().await,
            Err(Error::GrainUnavailable)
        );
        assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 4);
        assert!(tokens
            .find_one(doc! {"_id":"poison"})
            .await
            .unwrap()
            .is_some());
    }
}
