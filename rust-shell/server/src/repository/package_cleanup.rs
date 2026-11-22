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
impl Repository {
    pub async fn package_cleanup_candidates(&self) -> Result<Vec<String>, Error> {
        Ok(self.aggregate("packages",vec![doc! {"$match":{"$or":[{"status":"delete"},{"status":"ready","shouldCleanup":true}]}},doc! {"$project":{"_id":1}}]).await?.iter().map(|row|string(row,"_id")).collect())
    }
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
        let outcome=async {
            let packages=self.db.collection::<Document>("packages");
            let Some(pkg)=packages.find_one(doc! {"_id":id,"$or":[{"status":"delete"},{"status":"ready","shouldCleanup":true}]}).session(&mut tx).await.map_err(storage_error("package.cleanup"))? else {return Ok(None)};
            if string(&pkg,"status")=="ready" {
                // A write to the package conflicts with concurrent native publication.
                packages.update_one(doc! {"_id":id},doc! {"$inc":{"rustShellInstallRevision":1}}).session(&mut tx).await.map_err(storage_error("package.cleanup"))?;
                let app=string(&pkg,"appId");
                let notification_path=format!("appUpdates.{app}.packageId");
                let mut retained=truth(pkg.get("isAutoUpdated")) && !truth(pkg.get("rustShellUpdateNotified"));
                for (collection,filter) in [
                    ("grains",doc! {"packageId":id}),
                    ("userActions",doc! {"packageId":id}),
                    ("notifications",doc! {notification_path:id}),
                    ("settings",doc! {"_id":"preinstalledApps","value.packageId":id}),
                ] {
                    retained |= self.db.collection::<Document>(collection).find_one(filter).session(&mut tx).await.map_err(storage_error("package.cleanup_references"))?.is_some();
                }
                if retained {
                    packages.update_one(doc! {"_id":id},doc! {"$unset":{"shouldCleanup":""}}).session(&mut tx).await.map_err(storage_error("package.cleanup"))?;
                    return Ok(None);
                }
            }
            let generation=if string(&pkg,"rustShellDeleteGeneration").is_empty() {ObjectId::new().to_hex()} else {string(&pkg,"rustShellDeleteGeneration")};
            packages.update_one(doc! {"_id":id},doc! {"$set":{"status":"delete","rustShellDeleteGeneration":&generation},"$unset":{"shouldCleanup":""}}).session(&mut tx).await.map_err(storage_error("package.cleanup"))?;
            Ok(Some(PackageDeletion{id:id.into(),generation}))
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
