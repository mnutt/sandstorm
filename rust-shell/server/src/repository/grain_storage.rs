//! Storage usage comes from either the backend's owner total or local grain sizes.
//! Legacy databases did not record which source supplied a particular balance.
use super::{storage_error, writes, Error, Repository};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};

// A previous shell process may have been followed by a Meteor interval, during
// which quota-disabled size reports updated grain sizes without updating the owner.
pub(super) static STORAGE_EPOCH: std::sync::LazyLock<mongodb::bson::oid::ObjectId> =
    std::sync::LazyLock::new(mongodb::bson::oid::ObjectId::new);

pub(crate) struct StorageRefresh {
    owner: String,
    write_revision: Bson,
    storage_revision: Bson,
}

fn measurement(bytes: u64) -> Bson {
    i64::try_from(bytes)
        .map(Bson::Int64)
        .unwrap_or_else(|_| Bson::Double(bytes as f64))
}

fn db_error(error: mongodb::error::Error) -> Error {
    storage_error("grain_storage")(error)
}

impl Repository {
    pub(super) async fn request_storage_recount(
        &self,
        tx: &mut ClientSession,
        owner: &str,
    ) -> Result<(), Error> {
        self.db.collection::<Document>("users").update_one(doc! {"_id":owner},
            doc! {"$inc":{"rustShellStorageRevision":1},"$set":{"rustShellStoragePending":true}})
            .session(tx).await.map_err(db_error)?;
        Ok(())
    }

    // Apply a known delta only to per-grain totals. An absolute backend total has
    // no per-grain allocation. Keep it until a fresh reading replaces it.
    pub(super) async fn account_grain_size(
        &self,
        tx: &mut ClientSession,
        owner: &str,
        old: Option<&Bson>,
        size: &Bson,
    ) -> Result<(), Error> {
        let users = self.db.collection::<Document>("users");
        if let Some(old) = old {
            let filter = doc! {
                "_id": owner, "storageUsage": {"$exists":true}, "rustShellWholeStorage": false,
                "rustShellStorageEpoch": *STORAGE_EPOCH, "rustShellStoragePending": {"$ne":true}
            };
            let delta = doc! {"$subtract":[size,{"$ifNull":[{"$literal":old},0]}]};
            let update = doc! {"$set":{
                "storageUsage":{"$max":[0,{"$add":["$storageUsage",delta]}]},
                "rustShellStorageRevision":{"$add":[{"$ifNull":["$rustShellStorageRevision",0]},1]}
            }};
            let updated = users
                .update_one(filter, vec![update])
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
            if updated.matched_count == 1 {
                return Ok(());
            }
        }
        self.request_storage_recount(tx, owner).await
    }

    pub(crate) async fn report_grain_size(&self, grain: &str, bytes: u64) -> Result<(), Error> {
        let size = measurement(bytes);
        writes::retry_aborted(|| async {
            let mut tx = self.db.client().start_session().await.map_err(db_error)?;
            tx.start_transaction().await.map_err(db_error)?;
            let previous = self
                .db
                .collection::<Document>("grains")
                .find_one_and_update(doc! {"_id":grain}, doc! {"$set":{"size":&size}})
                .projection(doc! {"userId":1,"size":1})
                .session(&mut tx)
                .await
                .map_err(db_error)?;
            if let Some(previous) = previous {
                if previous.get("size") != Some(&size) {
                    let owner = previous
                        .get_str("userId")
                        .map_err(|_| Error::GrainUnavailable)?;
                    self.account_grain_size(&mut tx, owner, previous.get("size"), &size)
                        .await?;
                }
            } else {
                // Initial supervisor measurements may precede publication.
                let pending = self
                    .db
                    .collection::<Document>("rustShellPendingGrainDeletes")
                    .update_one(
                        doc! {"_id":grain,"creating":true},
                        doc! {"$set":{"size":&size}},
                    )
                    .session(&mut tx)
                    .await
                    .map_err(db_error)?;
                if pending.matched_count != 1 {
                    return Err(Error::GrainUnavailable);
                }
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    // A quota check can abort its transaction. Record its repair request on a
    // separate maintenance document so denial (or a read-only check) cannot undo it.
    pub(super) async fn queue_storage_check(&self, owner: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("rustShellMaintenance")
            .update_one(
                doc! {"_id":format!("storage:{owner}")},
                doc! {"$setOnInsert":{"storageOwner":owner}},
            )
            .upsert(true)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(crate) async fn pending_storage_recounts(&self) -> Result<Vec<String>, Error> {
        let mut owners: std::collections::BTreeSet<String> = self
            .db
            .collection::<Document>("users")
            .find(doc! {"rustShellStoragePending":true})
            .projection(doc! {"_id":1})
            .await
            .map_err(db_error)?
            .map_ok(|d| d.get_str("_id").unwrap_or_default().to_owned())
            .try_collect()
            .await
            .map_err(db_error)?;
        let checks: Vec<String> = self
            .db
            .collection::<Document>("rustShellMaintenance")
            .find(doc! {"_id":{"$regex":"^storage:"}})
            .projection(doc! {"storageOwner":1})
            .await
            .map_err(db_error)?
            .map_ok(|d| d.get_str("storageOwner").unwrap_or_default().to_owned())
            .try_collect()
            .await
            .map_err(db_error)?;
        owners.extend(checks);
        Ok(owners.into_iter().collect())
    }

    pub(crate) async fn begin_storage_refresh(
        &self,
        owner: &str,
    ) -> Result<Option<StorageRefresh>, Error> {
        let Some(user) = self
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":owner})
            .projection(doc! {"rustShellWriteRevision":1,"rustShellStorageRevision":1})
            .await
            .map_err(db_error)?
        else {
            self.db
                .collection::<Document>("rustShellMaintenance")
                .delete_one(doc! {"_id":format!("storage:{owner}")})
                .await
                .map_err(db_error)?;
            return Ok(None);
        };
        // Both create/delete and restore can have disk data without grain metadata.
        // The admitting transaction advances the account's write revision.
        for (collection, filter) in [
            ("rustShellPendingGrainDeletes", doc! {"ownerId":owner}),
            (
                "rustShellBackups",
                doc! {"accountId":owner,"restoreGrainId":{"$exists":true}},
            ),
        ] {
            if self
                .db
                .collection::<Document>(collection)
                .find_one(filter)
                .projection(doc! {"_id":1})
                .await
                .map_err(db_error)?
                .is_some()
            {
                return Ok(None);
            }
        }
        Ok(Some(StorageRefresh {
            owner: owner.to_owned(),
            write_revision: user
                .get("rustShellWriteRevision")
                .cloned()
                .unwrap_or(Bson::Null),
            storage_revision: user
                .get("rustShellStorageRevision")
                .cloned()
                .unwrap_or(Bson::Null),
        }))
    }

    pub(crate) async fn unmeasured_grains(&self, owner: &str) -> Result<Vec<String>, Error> {
        self.db
            .collection::<Document>("grains")
            .find(doc! {"userId":owner,"size":{"$exists":false}})
            .projection(doc! {"_id":1})
            .limit(8)
            .await
            .map_err(db_error)?
            .map_ok(|d| d.get_str("_id").unwrap_or_default().to_owned())
            .try_collect()
            .await
            .map_err(db_error)
    }

    pub(crate) async fn backfill_grain_size(
        &self,
        owner: &str,
        grain: &str,
        bytes: u64,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("grains")
            .update_one(
                doc! {"_id":grain,"userId":owner,"size":{"$exists":false}},
                doc! {"$set":{"size":measurement(bytes)}},
            )
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn local_storage_total(
        &self,
        tx: &mut ClientSession,
        owner: &str,
    ) -> Result<(Bson, bool), Error> {
        let mut cursor = self.db.collection::<Document>("grains").aggregate([
            doc! {"$match":{"userId":owner}},
            doc! {"$group":{"_id":Bson::Null,"bytes":{"$sum":"$size"},"missing":{"$max":{"$eq":[{"$type":"$size"},"missing"]}}}}
        ]).session(&mut *tx).await.map_err(db_error)?;
        let totals = cursor
            .next(tx)
            .await
            .transpose()
            .map_err(db_error)?
            .unwrap_or_default();
        Ok((
            totals.get("bytes").cloned().unwrap_or(Bson::Int32(0)),
            totals.get_bool("missing").unwrap_or(false),
        ))
    }

    // The revision check and publication share a short transaction after all RPCs.
    pub(crate) async fn finish_storage_refresh(
        &self,
        refresh: StorageRefresh,
        whole: Option<u64>,
    ) -> Result<bool, Error> {
        let mut tx = self.db.client().start_session().await.map_err(db_error)?;
        tx.start_transaction().await.map_err(db_error)?;
        let size = if let Some(bytes) = whole {
            measurement(bytes)
        } else {
            let (total, missing) = self.local_storage_total(&mut tx, &refresh.owner).await?;
            if missing {
                return Ok(false);
            }
            total
        };
        let applied = self.db.collection::<Document>("users").update_one(doc! {
                "_id":&refresh.owner,"rustShellWriteRevision":refresh.write_revision,"rustShellStorageRevision":refresh.storage_revision
            },doc! {"$set":{"storageUsage":size,"rustShellWholeStorage":whole.is_some(),"rustShellStorageEpoch":*STORAGE_EPOCH},
                "$inc":{"rustShellStorageRevision":1},"$unset":{"rustShellStoragePending":""}})
            .session(&mut tx).await.map_err(db_error)?;
        if applied.matched_count == 1 {
            self.db
                .collection::<Document>("rustShellMaintenance")
                .delete_one(doc! {"_id":format!("storage:{}",refresh.owner)})
                .session(&mut tx)
                .await
                .map_err(db_error)?;
        }
        writes::commit_once_more_if_unknown(&mut tx).await?;
        Ok(applied.matched_count == 1)
    }
    #[cfg(test)]
    pub async fn record_storage_usage(&self, owner: &str, bytes: u64) -> Result<(), Error> {
        if let Some(refresh) = self.begin_storage_refresh(owner).await? {
            self.finish_storage_refresh(refresh, Some(bytes)).await?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests;
