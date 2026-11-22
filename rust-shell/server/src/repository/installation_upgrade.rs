//! Upgrade selection, package retention and session invalidation are one write.
use super::{
    error::storage_error, installations::validate_package_id, unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, Bson, Document},
    options::ReturnDocument,
};

pub struct GrainUpgrade {
    pub owner_id: String,
    pub grain_ids: Vec<String>,
}

impl Repository {
    pub async fn upgrade_installation(&self, token: &str, id: &str) -> Result<GrainUpgrade, Error> {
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
                return Err(Error::Invalid("Install this version before upgrading grains."));
            }
            let grains = self.db.collection::<Document>("grains");
            let selector = doc! {"userId":&account.account_id,"appId":app,"appVersion":{"$lte":version},"packageId":{"$ne":id}};
            let mut cursor = grains.find(selector.clone()).projection(doc! {"_id":1}).session(&mut *tx).await
                .map_err(storage_error("installation.upgrade_grains"))?;
            let mut grain_ids = Vec::new();
            while cursor.advance(&mut *tx).await.map_err(storage_error("installation.upgrade_grains"))? {
                let row = cursor.deserialize_current().map_err(storage_error("installation.upgrade_grains"))?;
                grain_ids.push(row.get_str("_id").map_err(|_| unavailable())?.to_owned());
            }
            let mut salt = [0u8;32];
            getrandom::fill(&mut salt).map_err(|_| unavailable())?;
            let salt: String = salt.iter().map(|b| format!("{b:02x}")).collect();
            grains.update_many(selector,doc! {"$set":{"packageId":id,"appVersion":version,"packageSalt":salt}})
                .session(&mut *tx).await.map_err(storage_error("installation.upgrade_grains"))?;
            self.db.collection::<Document>("sessions").delete_many(doc! {"grainId":{"$in":&grain_ids}})
                .session(&mut *tx).await.map_err(storage_error("installation.upgrade_sessions"))?;
            Ok(GrainUpgrade {owner_id:account.account_id.clone(),grain_ids})
        }.await;
        write.finish(outcome).await
    }
}
