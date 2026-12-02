//! Claim deletion before filesystem I/O; retire metadata and assets only after acknowledgment.
use super::{
    error::storage_error,
    presentation::{string, truth},
    Error, Repository,
};
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, Document},
    options::ReadConcern,
};

#[derive(Clone)]
pub struct PackageDeletion {
    pub id: String,
    pub generation: String,
}
fn assets(value: &Bson, ids: &mut Vec<String>) {
    match value {
        Bson::Document(doc) => {
            for (key, value) in doc {
                if matches!(
                    key.as_str(),
                    "assetId" | "assetId2xDpi" | "defaultTextAssetId"
                ) {
                    if let Some(id) = value.as_str() {
                        ids.push(id.into());
                    }
                } else {
                    assets(value, ids);
                }
            }
        }
        Bson::Array(values) => {
            for value in values {
                assets(value, ids);
            }
        }
        _ => {}
    }
}
pub(super) fn deletion_candidates() -> Document {
    doc! {"$or": [
        {"status": "delete"},
        {"status": "ready", "shouldCleanup": true},
        {"status": "failed", "rustShellUploadCleanup": true},
    ]}
}

impl Repository {
    pub async fn claim_package_delete(&self, id: &str) -> Result<Option<PackageDeletion>, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("package.cleanup"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("package.cleanup"))?;
        let outcome = async {
            let packages = self.db.collection::<Document>("packages");
            let mut candidate = deletion_candidates();
            candidate.insert("_id", id);
            let Some(pkg) = packages.find_one(candidate)
                .projection(doc! {"status":1,"appId":1,"isAutoUpdated":1,
                    "rustShellUpdateNotified":1,"rustShellDeleteGeneration":1})
                .session(&mut tx).await.map_err(storage_error("package.cleanup"))?
            else { return Ok(None); };

            if string(&pkg, "status") != "delete" {
                let app = string(&pkg, "appId");
                let notification = if app.is_empty() {
                    // An interrupted upload may have no verified app ID yet.
                    // Only app-update notices enter the partial index.
                    let updates = doc! {"$cond":[{"$eq":[{"$type":"$appUpdates"},"object"]},"$appUpdates",{}]};
                    doc! {"appUpdates":{"$exists":true},"$expr":{"$in":[{"$literal":id},{"$map":{
                        "input":{"$objectToArray":updates},"as":"update","in":"$$update.v.packageId"
                    }}]}}
                } else {
                    doc! {"appUpdates":{"$exists":true},format!("appUpdates.{app}.packageId"):id}
                };
                let mut retained = truth(pkg.get("isAutoUpdated")) && !truth(pkg.get("rustShellUpdateNotified"));
                for (collection, filter) in [
                    ("grains", doc! {"packageId":id}),
                    ("userActions", doc! {"packageId":id}),
                    ("settings", doc! {"_id":"preinstalledApps","value.packageId":id}),
                    ("notifications", notification),
                ] {
                    if retained { break; }
                    retained = self.db.collection::<Document>(collection).find_one(filter)
                        .projection(doc! {"_id":1}).session(&mut tx).await
                        .map_err(storage_error("package.cleanup_references"))?.is_some();
                }
                if retained {
                    // A failed upload remains eligible after its last reference goes away.
                    if string(&pkg, "status") == "ready" {
                        packages.update_one(doc! {"_id":id}, doc! {"$unset":{"shouldCleanup":""}})
                            .session(&mut tx).await.map_err(storage_error("package.cleanup"))?;
                    }
                    return Ok(None);
                }
            }
            let generation = pkg.get_str("rustShellDeleteGeneration").ok()
                .filter(|value| !value.is_empty()).map(str::to_owned)
                .unwrap_or_else(|| ObjectId::new().to_hex());
            packages.update_one(doc! {"_id":id}, doc! {"$set":{
                "status":"delete","rustShellDeleteGeneration":&generation},"$unset":{"shouldCleanup":""}})
                .session(&mut tx).await.map_err(storage_error("package.cleanup"))?;
            Ok(Some(PackageDeletion { id: id.into(), generation }))
        }.await;
        match outcome {
            Ok(job) => {
                super::writes::commit_once_more_if_unknown(&mut tx).await?;
                Ok(job)
            }
            Err(e) => {
                let _ = tx.abort_transaction().await;
                Err(e)
            }
        }
    }
    pub async fn finish_package_delete(&self, job: &PackageDeletion) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("package.cleanup_finish"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("package.cleanup_finish"))?;
        let outcome=async {
            let Some(pkg)=self.db.collection::<Document>("packages").find_one_and_delete(doc! {"_id":&job.id,"status":"delete","rustShellDeleteGeneration":&job.generation}).session(&mut tx).await.map_err(storage_error("package.cleanup_finish"))? else {return Ok(())};
            let mut ids=Vec::new();
            if let Some(manifest)=pkg.get("manifest") {assets(manifest,&mut ids);}
            for id in ids {
                let assets=self.db.collection::<Document>("staticAssets");
                assets.update_one(doc! {"_id":&id},doc! {"$inc":{"refcount":-1}}).session(&mut tx).await.map_err(storage_error("package.cleanup_assets"))?;
                assets.delete_one(doc! {"_id":id,"refcount":{"$lte":0}}).session(&mut tx).await.map_err(storage_error("package.cleanup_assets"))?;
            }
            Ok(())
        }.await;
        match outcome {
            Ok(()) => super::writes::commit_once_more_if_unknown(&mut tx).await,
            Err(e) => {
                let _ = tx.abort_transaction().await;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests;
