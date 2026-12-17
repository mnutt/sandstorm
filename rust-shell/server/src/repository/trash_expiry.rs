//! Standalone trash retention. The scan nominates candidates; only the
//! transaction that still sees the expired timestamp can remove them.
use super::{storage_error, writes, Error, Repository};
use futures::{StreamExt, TryStreamExt};
use mongodb::{
    bson::{doc, DateTime, Document},
    options::ReadConcern,
    ClientSession,
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const BATCH: u32 = 64;

impl Repository {
    pub(crate) async fn expire_trash(self: Arc<Self>) {
        loop {
            let cutoff = DateTime::from_millis(DateTime::now().timestamp_millis() - RETENTION_MS);
            let grains = self.expire_trashed_grains(cutoff).await;
            let tokens = self.expire_trashed_tokens(cutoff).await;
            let delay = match grains.and(tokens) {
                Ok(()) => DAY,
                Err(error) => {
                    eprintln!("Rust shell trash expiration: {error:?}");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(delay).await;
        }
    }

    async fn trash_transaction(&self) -> Result<ClientSession, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("trash.session"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("trash.transaction"))?;
        Ok(tx)
    }

    async fn expire_trashed_grains(&self, cutoff: DateTime) -> Result<(), Error> {
        let mut rows = self.db.collection::<Document>("grains")
            .find(doc! {"trashed":{"$lt":cutoff}, "_id":{"$type":"string"}, "userId":{"$type":"string"}})
            .projection(doc! {"userId":1}).batch_size(BATCH)
            .await.map_err(storage_error("trash.grains"))?;
        let mut outcome = Ok(());
        while let Some(row) = rows
            .try_next()
            .await
            .map_err(storage_error("trash.grains"))?
        {
            let (Ok(id), Ok(owner)) = (row.get_str("_id"), row.get_str("userId")) else {
                continue;
            };
            if let Err(error) =
                writes::retry_aborted(|| self.expire_owned_grain(id, owner, cutoff)).await
            {
                outcome = Err(error);
            }
        }
        outcome
    }

    async fn expire_owned_grain(
        &self,
        id: &str,
        owner: &str,
        cutoff: DateTime,
    ) -> Result<(), Error> {
        let mut tx = self.trash_transaction().await?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one_and_delete(doc! {"_id":id,"userId":owner,"trashed":{"$lt":cutoff}})
            .projection(doc! {"appId":1,"lastUsed":1,"size":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("trash.expire_grain"))?;
        if let Some(grain) = grain {
            let account = self
                .db
                .collection::<Document>("users")
                .find_one(doc! {"_id":owner})
                .projection(doc! {"experiments":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("trash.owner"))?;
            self.queue_deleted_grain(
                &mut tx,
                id,
                owner,
                &grain,
                account.as_ref().and_then(|a| a.get("experiments")),
            )
            .await?;
        }
        writes::commit_once_more_if_unknown(&mut tx).await
    }

    async fn expire_trashed_tokens(&self, cutoff: DateTime) -> Result<(), Error> {
        let rows = self.db.collection::<Document>("apiTokens")
            .find(doc! {"trashed":{"$lt":cutoff},"_id":{"$type":"string"},"grainId":{"$type":"string"},
                "owner.user.accountId":{"$type":"string"}})
            .projection(doc! {"grainId":1,"owner.user.accountId":1})
            .batch_size(BATCH).await.map_err(storage_error("trash.tokens"))?;
        let mut pages = rows.try_chunks(BATCH as usize);
        let mut outcome = Ok(());
        while let Some(page) = pages.next().await {
            let mut groups = BTreeMap::<(String, String), Vec<String>>::new();
            for row in page.map_err(|e| storage_error("trash.tokens")(e.1))? {
                let (Ok(grain), Some(owner), Ok(id)) = (
                    row.get_str("grainId"),
                    super::presentation::at(&row, "owner.user.accountId").and_then(|v| v.as_str()),
                    row.get_str("_id"),
                ) else {
                    continue;
                };
                groups
                    .entry((grain.to_owned(), owner.to_owned()))
                    .or_default()
                    .push(id.to_owned());
            }
            for ((grain, owner), ids) in groups {
                if let Err(error) = writes::retry_aborted(|| async {
                    let mut tx = self.trash_transaction().await?;
                    self.forget_recipient_tokens(
                        &mut tx,
                        &grain,
                        &owner,
                        doc! {"_id":{"$in":&ids},"trashed":{"$lt":cutoff}},
                    )
                    .await?;
                    writes::commit_once_more_if_unknown(&mut tx).await
                })
                .await
                {
                    outcome = Err(error);
                }
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests;
