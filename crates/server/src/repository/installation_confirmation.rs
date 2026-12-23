//! Publish verified package actions atomically with account authorization.
use super::{
    error::storage_error, installations::validate_package_id, unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, Document},
    options::ReturnDocument,
};

impl Repository {
    pub async fn confirm_installation(
        &self,
        token: &str,
        id: &str,
        allow_downgrade: bool,
    ) -> Result<(), Error> {
        validate_package_id(id)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            if !self.account_is_invited(&mut *tx, account).await? {
                return Err(Error::InstallInvitationRequired);
            }
            let packages = self.db.collection::<Document>("packages");
            // Conflict with a cleanup claim as well as package replacement. This
            // revision is also checked by the legacy cleanup worker before I/O.
            let package = packages
                .find_one_and_update(
                    doc! {"_id":id,"status":"ready"},
                    doc! {"$inc":{"rustShellInstallRevision":1},"$unset":{"shouldCleanup":""}},
                )
                .return_document(ReturnDocument::After)
                .session(&mut *tx)
                .await
                .map_err(storage_error("installation.confirm_package"))?
                .ok_or(Error::Invalid("The package is not ready to install."))?;
            let app_id = package.get_str("appId").map_err(|_| unavailable())?;
            let manifest = package
                .get_document("manifest")
                .map_err(|_| unavailable())?;
            let version = manifest
                .get("appVersion")
                .filter(|value| matches!(value, Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_)))
                .ok_or_else(unavailable)?;
            let actions = self.db.collection::<Document>("userActions");
            let mine = doc! {"userId":&account.account_id,"appId":app_id};
            let mut newer = mine.clone();
            newer.insert("appVersion", doc! {"$gt":version});
            if !allow_downgrade
                && actions
                    .find_one(newer)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("installation.check_version"))?
                    .is_some()
            {
                return Err(Error::Invalid("A newer app version is already installed."));
            }
            let rows = action_documents(&account.account_id, id, &package)?;
            let removed = actions
                .delete_many(mine)
                .session(&mut *tx)
                .await
                .map_err(storage_error("installation.replace_actions"))?;
            if !rows.is_empty() {
                actions
                    .insert_many(rows)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("installation.insert_actions"))?;
            }
            // One notification can contain updates for several apps. Only
            // consume the release this account actually installed.
            if removed.deleted_count > 0 && !app_id.contains('.') && !app_id.starts_with('$') {
                let notices = self.db.collection::<Document>("notifications");
                let path = format!("appUpdates.{app_id}");
                let updated = notices
                    .update_one(
                        doc! {"userId":&account.account_id,format!("{path}.packageId"):id},
                        doc! {"$unset":{path:""}},
                    )
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("installation.consume_update"))?;
                if updated.modified_count > 0 {
                    notices
                        .delete_one(doc! {"userId":&account.account_id,"appUpdates":{}})
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("installation.clear_updates"))?;
                }
            }
            if removed.deleted_count > 0 {
                // The newly referenced package was protected above; only obsolete
                // versions need the existing installer's durable cleanup queue.
                packages
                    .update_many(
                        doc! {"appId":app_id,"status":"ready","_id":{"$ne":id}},
                        doc! {"$set":{"shouldCleanup":true}},
                    )
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("installation.queue_cleanup"))?;
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }
}

pub(super) fn action_documents(
    account: &str,
    id: &str,
    package: &Document,
) -> Result<Vec<Document>, Error> {
    let app_id = package.get_str("appId").map_err(|_| unavailable())?;
    let manifest = package
        .get_document("manifest")
        .map_err(|_| unavailable())?;
    let mut rows = Vec::new();
    let manifest_actions: &[Bson] = match manifest.get("actions") {
        None => &[],
        Some(Bson::Array(actions)) => actions,
        _ => return Err(unavailable()),
    };
    for action in manifest_actions {
        let action = action.as_document().ok_or_else(unavailable)?;
        let input = action.get_document("input").map_err(|_| unavailable())?;
        if !input.contains_key("none") {
            continue;
        }
        let mut row =
            doc! {"_id":ObjectId::new().to_hex(),"userId":account,"packageId":id,"appId":app_id};
        for key in ["appTitle", "appMarketingVersion", "appVersion"] {
            if let Some(value) = manifest.get(key) {
                row.insert(key, value.clone());
            }
        }
        for key in ["title", "nounPhrase", "command"] {
            if let Some(value) = action.get(key) {
                row.insert(key, value.clone());
            }
        }
        rows.push(row);
    }
    Ok(rows)
}
