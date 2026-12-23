//! Upgrade selection, package retention and session invalidation are one write.
use super::{
    error::storage_error, installations::validate_package_id, unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, Bson, Document},
    options::ReturnDocument,
};

#[derive(Debug)]
pub(crate) struct UpgradeShutdown {
    pub grain: String,
    pub generation: u32,
}

pub(super) fn upgrade_generation(row: &Document) -> Result<u32, Error> {
    match row.get("rustUpgradeGeneration") {
        None => Ok(0),
        Some(Bson::Int32(v)) => u32::try_from(*v).map_err(|_| unavailable()),
        Some(Bson::Int64(v)) => u32::try_from(*v).map_err(|_| unavailable()),
        _ => Err(unavailable()),
    }
}

impl UpgradeShutdown {
    fn filter(&self) -> Document {
        doc! {"_id":&self.grain,"rustPendingUpgrade":true,"rustUpgradeGeneration":i64::from(self.generation)}
    }
}

const PAGE_SIZE: usize = 64;

impl Repository {
    pub async fn upgrade_installation(&self, token: &str, id: &str) -> Result<u64, Error> {
        self.change_grain_versions(token, id, false).await
    }

    pub async fn downgrade_grains(&self, token: &str, id: &str) -> Result<u64, Error> {
        self.change_grain_versions(token, id, true).await
    }

    async fn change_grain_versions(
        &self,
        token: &str,
        id: &str,
        downgrade: bool,
    ) -> Result<u64, Error> {
        validate_package_id(id)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            if !self.account_is_invited(&mut *tx, account).await? {
                return Err(Error::InstallInvitationRequired);
            }
            let package = self.db.collection::<Document>("packages").find_one_and_update(
                doc! {"_id":id,"status":"ready"},
                doc! {"$inc":{"rustShellInstallRevision":1},"$unset":{"shouldCleanup":""}},
            ).return_document(ReturnDocument::After).session(&mut *tx).await
                .map_err(storage_error("installation.upgrade_package"))?
                .ok_or(Error::Invalid("The package is not ready to install."))?;
            let app = package.get_str("appId").map_err(|_| unavailable())?;
            let manifest = package.get_document("manifest").map_err(|_| unavailable())?;
            let version = manifest.get("appVersion").filter(|value| matches!(value, Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_))).ok_or_else(unavailable)?;
            let actions = self.db.collection::<Document>("userActions");
            if actions.find_one(doc! {"userId":&account.account_id,"appId":app,"appVersion":{"$gt":version}})
                .session(&mut *tx).await.map_err(storage_error("installation.upgrade_version"))?.is_some() {
                return Err(Error::Invalid("A newer app version is already installed."));
            }
            if actions.find_one(doc! {"userId":&account.account_id,"appId":app,"packageId":id})
                .session(&mut *tx).await.map_err(storage_error("installation.upgrade_installed"))?.is_none() {
                return Err(Error::Invalid("Install this version before changing grain versions."));
            }
            let grains = self.db.collection::<Document>("grains");
            let versions = if downgrade { doc! {"$gt":version} } else { doc! {"$lte":version} };
            let selector = doc! {"userId":&account.account_id,"appId":app,"appVersion":versions,"packageId":{"$ne":id}};
            let mut salt = [0u8;32];
            getrandom::fill(&mut salt).map_err(|_| unavailable())?;
            let salt: String = salt.iter().map(|b| format!("{b:02x}")).collect();
            // Stream through a stable index key. Bound the ID lists for the writes
            // and session revocations while preserving all-or-nothing publication.
            let mut cursor = grains.find(selector)
                .sort(doc! {"_id": 1})
                .batch_size(PAGE_SIZE as u32)
                .projection(doc! {"packageId": 1})
                .session(&mut *tx).await.map_err(storage_error("installation.upgrade_grains"))?;
            let mut changed = 0;
            loop {
                let mut ids = Vec::new();
                let mut previous = std::collections::HashSet::new();
                while ids.len() < PAGE_SIZE {
                    let Some(row) = cursor.next(&mut *tx).await.transpose()
                        .map_err(storage_error("installation.upgrade_grains"))? else { break };
                    ids.push(row.get_str("_id").map_err(|_| unavailable())?.to_owned());
                    if let Ok(package) = row.get_str("packageId") {
                        previous.insert(package.to_owned());
                    }
                }
                if ids.is_empty() {
                    break;
                }
                grains.update_many(doc! {"_id":{"$in":&ids}},doc! {"$set":{"packageId":id,"appVersion":version,"packageSalt":&salt,"rustPendingUpgrade":true},"$inc":{"rustUpgradeGeneration":1}})
                    .session(&mut *tx).await.map_err(storage_error("installation.upgrade_grains"))?;
                self.delete_views(tx, doc! {"grainId":{"$in":&ids}}).await?;
                self.db.collection::<Document>("packages").update_many(
                    doc! {"_id":{"$in":previous.into_iter().collect::<Vec<_>>()},"status":"ready"},
                    doc! {"$set":{"shouldCleanup":true}},
                ).session(&mut *tx).await.map_err(storage_error("installation.queue_cleanup"))?;
                changed += ids.len() as u64;
                if ids.len() < PAGE_SIZE {
                    break;
                }
            }
            Ok(changed)
        }.await;
        let result = write.finish(outcome).await?;
        if result > 0 {
            self.file_changes.notify(Some("grains"), true);
        }
        Ok(result)
    }

    pub(crate) async fn upgrade_pending(&self, job: &UpgradeShutdown) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<Document>("grains")
            .find_one(job.filter())
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("installation.pending_shutdown"))?
            .is_some())
    }

    pub(crate) async fn finish_upgrade_shutdown(&self, job: &UpgradeShutdown) -> Result<(), Error> {
        self.db
            .collection::<Document>("grains")
            .update_one(job.filter(), doc! {"$unset":{"rustPendingUpgrade":1}})
            .await
            .map_err(storage_error("installation.finish_shutdown"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
