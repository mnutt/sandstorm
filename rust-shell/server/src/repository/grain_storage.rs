//! Supervisor measurements and owner storage accounting.
use super::{storage_error, writes, Error, Repository};
use mongodb::bson::{doc, Bson, Document};

impl Repository {
    pub(crate) async fn report_grain_size(&self, grain: &str, bytes: u64) -> Result<(), Error> {
        // BSON has signed integers. Preserve the legacy numeric range for larger measurements.
        let size = i64::try_from(bytes)
            .map(Bson::Int64)
            .unwrap_or_else(|_| Bson::Double(bytes as f64));
        writes::retry_aborted(|| async {
            let err = storage_error("grain_storage.report");
            let mut tx = self.db.client().start_session().await.map_err(err)?;
            tx.start_transaction()
                .await
                .map_err(storage_error("grain_storage.begin"))?;
            let Some(previous) = self
                .db
                .collection::<Document>("grains")
                .find_one_and_update(doc! {"_id":grain}, doc! {"$set":{"size":&size}})
                .projection(doc! {"userId":1, "size":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("grain_storage.measure"))?
            else {
                // Initial supervisor measurements can precede the start acknowledgement.
                // Publication takes the latest measurement and accounts for it exactly once.
                let measured = self
                    .db
                    .collection::<Document>("rustShellPendingGrainDeletes")
                    .update_one(
                        doc! {"_id":grain,"creating":true},
                        doc! {"$set":{"size":&size}},
                    )
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("grain_storage.initial"))?;
                if measured.matched_count != 1 {
                    return Err(Error::GrainUnavailable);
                }
                return writes::commit_once_more_if_unknown(&mut tx).await;
            };

            // Older grains without a baseline may already be counted in whole-account usage.
            if let Some(old) = previous.get("size") {
                if old != &size && self.quotas_configured(&mut tx).await? {
                    let owner = previous
                        .get_str("userId")
                        .map_err(|_| Error::GrainUnavailable)?;
                    self.db
                        .collection::<Document>("users")
                        .update_one(
                            doc! {"_id":owner},
                            vec![doc! {
                                "$set":{"storageUsage":{"$add":[
                                    {"$ifNull":["$storageUsage",0]},
                                    {"$subtract":[&size, {"$ifNull":[{"$literal":old},0]}]}
                                ]}}
                            }],
                        )
                        .session(&mut tx)
                        .await
                        .map_err(storage_error("grain_storage.account"))?;
                }
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    pub async fn record_storage_usage(&self, owner: &str, bytes: u64) -> Result<(), Error> {
        let size = i64::try_from(bytes)
            .map_err(|_| Error::Invalid("Storage usage exceeds the database integer range."))?;
        self.db
            .collection::<Document>("users")
            .update_one(doc! {"_id":owner}, doc! {"$set":{"storageUsage":size}})
            .await
            .map_err(storage_error("shared_links.storage_usage"))?;
        Ok(())
    }
}
