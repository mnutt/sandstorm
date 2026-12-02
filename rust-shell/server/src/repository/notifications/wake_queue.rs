use super::{storage_error, Error, Repository, WakeLock};
use crate::repository::token_hash;
use futures::TryStreamExt;
use mongodb::bson::{self, doc, Document};

const PAGE_SIZE: usize = 32;

#[derive(Debug, serde::Deserialize)]
pub(crate) struct WakeRelease {
    #[serde(flatten)]
    pub(crate) wake: WakeLock,
    #[serde(default)]
    pub(crate) cancel: bool,
}

pub(crate) struct WakeReleasePage {
    pub(crate) jobs: Vec<WakeRelease>,
    pub(crate) next: Option<String>,
}

impl Repository {
    pub(crate) async fn acknowledge_wake_release(
        &self,
        wake: &WakeLock,
        cancel: bool,
    ) -> Result<(), Error> {
        let mut filter = doc! {"_id":token_hash(&wake.token), "grain":&wake.grain, "id":i64::from(wake.id),"token":&wake.token};
        if cancel {
            filter.insert("cancel", true);
        } else {
            filter.insert(
                "$or",
                [doc! {"cancel":false}, doc! {"cancel":{"$exists":false}}].to_vec(),
            );
        }
        self.db
            .collection::<Document>("rustShellWakeReleases")
            .delete_one(filter)
            .await
            .map_err(storage_error("wake.finish"))?;
        Ok(())
    }
    pub(crate) async fn wake_release_page(
        &self,
        after: Option<&str>,
    ) -> Result<WakeReleasePage, Error> {
        // Queue keys are string token hashes. The type filter also excludes foreign BSON keys.
        let filter = match after {
            Some(key) => doc! {"_id": {"$gt": key}},
            None => doc! {"_id": {"$type": "string"}},
        };
        let err = |e| storage_error("wake.pending")(e);
        let mut cursor = self
            .db
            .collection::<Document>("rustShellWakeReleases")
            .find(filter)
            .projection(doc! {"grain":1, "id":1, "token":1, "cancel":1})
            .sort(doc! {"_id":1})
            .limit(PAGE_SIZE as i64)
            .await
            .map_err(err)?;
        let mut jobs = Vec::new();
        let mut last = None;
        let mut rows = 0;
        while let Some(row) = cursor.try_next().await.map_err(err)? {
            let Ok(key) = row.get_str("_id") else {
                continue;
            };
            let key = key.to_owned();
            rows += 1;
            if let Ok(job) = bson::deserialize_from_document::<WakeRelease>(row) {
                if job.wake.grain.len() >= 8
                    && !job.wake.grain.starts_with('.')
                    && !job.wake.grain.contains(['/', '\0'])
                    && !job.wake.token.is_empty()
                    && token_hash(&job.wake.token) == key
                {
                    jobs.push(job);
                }
            }
            last = Some(key);
        }
        if jobs.len() < rows {
            eprintln!("Rust shell wake release scan skipped malformed records");
        }
        Ok(WakeReleasePage {
            jobs,
            next: if rows == PAGE_SIZE { last } else { None },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "owns a disposable Mongo replica set"]
    async fn wake_pages_advance_past_invalid_and_unacknowledged_records() {
        let (_dir, _mongod, repo) = crate::repository::test_replica::fixture().await;
        let collection = repo.db.collection::<Document>("rustShellWakeReleases");
        let mut rows: Vec<_> = (0..PAGE_SIZE)
            .map(|i| doc! {"_id":format!("!{i:02}")})
            .collect();
        rows.push(doc! {"_id":7});
        rows.push(doc! {"_id":"!bad-hash","grain":"fixture-grain","id":1,"token":"other"});
        rows.push(doc! {"_id":token_hash("wrong-mode"),"grain":"fixture-grain","id":1,"token":"wrong-mode","cancel":"true"});
        for grain in ["short", ".invalid", "invalid/grain", "invalid\0grain"] {
            rows.push(doc! {"_id":token_hash(grain),"grain":grain,"id":1,"token":grain});
        }
        for i in 0..(PAGE_SIZE + 3) {
            let token = format!("wake-{i}");
            let mut row =
                doc! {"_id":token_hash(&token),"grain":"fixture-grain","id":i as i64,"token":token};
            if i % 2 == 1 {
                row.insert("cancel", true);
            }
            rows.push(row);
        }
        collection.insert_many(rows).await.unwrap();
        let first = repo.wake_release_page(None).await.unwrap();
        assert!(first.jobs.is_empty());
        let mut after = Some(first.next.unwrap());
        let mut seen = std::collections::HashSet::new();
        while let Some(key) = after.take() {
            let page = repo.wake_release_page(Some(&key)).await.unwrap();
            assert!(page.jobs.len() <= PAGE_SIZE);
            for job in page.jobs {
                assert_eq!(job.cancel, job.wake.id % 2 == 1);
                assert!(seen.insert(job.wake.id));
            }
            after = page.next;
            assert!(after.as_ref().is_none_or(|next| next > &key));
        }
        assert_eq!(seen.len(), PAGE_SIZE + 3);
        let wake = WakeLock {
            grain: "fixture-grain".into(),
            id: 1,
            token: "wake-1".into(),
        };
        let key = doc! {"_id":token_hash(&wake.token)};
        repo.acknowledge_wake_release(&wake, false).await.unwrap();
        assert!(collection.find_one(key.clone()).await.unwrap().is_some());
        repo.acknowledge_wake_release(&wake, true).await.unwrap();
        assert!(collection.find_one(key).await.unwrap().is_none());
    }
}
