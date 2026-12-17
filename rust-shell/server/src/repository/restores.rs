//! Durable upload/restore state. Long-running I/O never holds a Mongo transaction.
mod upload;
use super::error::storage_error;
use super::records::{BackupRecord, BackupState, RestoreTarget};
use super::{
    backups::BACKUP_LIFETIME_MS, presentation::string, unavailable, BackupInfo, Error, Repository,
};
use crate::domain::RestorePlan;
use mongodb::bson::{doc, DateTime, Document};
fn random_id() -> Result<String, Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
impl Repository {
    pub async fn prepare_restore(&self, token: &str) -> Result<String, Error> {
        crate::repository::writes::retry_aborted(|| self.prepare_restore_once(token)).await
    }

    async fn prepare_restore_once(&self, token: &str) -> Result<String, Error> {
        let id = random_id()?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            self.check_restore_policy(&mut *tx, account).await?;
            self.db
                .collection::<BackupRecord>("rustShellBackups")
                .insert_one(BackupRecord {
                    id: id.clone(),
                    account_id: account.account_id.clone(),
                    state: BackupState::AwaitingUpload,
                    expires: DateTime::from_millis(
                        DateTime::now().timestamp_millis() + BACKUP_LIFETIME_MS,
                    ),
                    grain_id: None,
                    name: None,
                    restore_grain_id: None,
                })
                .session(&mut *tx)
                .await
                .map_err(storage_error("restores.prepare_restore"))?;

            Ok(id)
        }
        .await;
        write.finish(result).await
    }
    pub async fn claim_restore(&self, token: &str, id: &str) -> Result<RestorePlan, Error> {
        super::writes::retry_aborted(|| self.claim_archive(token, id, BackupState::Uploaded)).await
    }

    pub(crate) async fn claim_clone(&self, token: &str, id: &str) -> Result<RestorePlan, Error> {
        super::writes::retry_aborted(|| self.claim_archive(token, id, BackupState::Ready)).await
    }

    async fn claim_archive(
        &self,
        token: &str,
        id: &str,
        state: BackupState,
    ) -> Result<RestorePlan, Error> {
        let grain_id = random_id()?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            self.check_restore_policy(&mut *tx, account).await?;
            let changed = self
                .db
                .collection::<Document>("rustShellBackups")
                .update_one(
                    doc! {
                        "_id": id, "accountId": &account.account_id, "state": state,
                        "expires": {"$gt": DateTime::now()},
                    },
                    doc! {"$set": {"state": BackupState::Restoring, "restoreGrainId": &grain_id}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("restores.claim_restore"))?;
            if changed.modified_count != 1 {
                return Err(Error::BackupUnavailable);
            }

            self.request_storage_recount(tx, &account.account_id)
                .await?;
            Ok(RestorePlan {
                id: id.into(),
                owner_id: account.account_id.clone(),
                grain_id,
            })
        }
        .await;
        write.finish(result).await
    }
    pub async fn publish_restore(
        &self,
        token: &str,
        plan: &RestorePlan,
        info: &BackupInfo,
        copy: Option<&super::TransferCopy>,
    ) -> Result<(), Error> {
        super::writes::retry_aborted(|| self.try_publish_restore(token, plan, info, copy)).await
    }

    async fn try_publish_restore(
        &self,
        token: &str,
        plan: &RestorePlan,
        info: &BackupInfo,
        copy: Option<&super::TransferCopy>,
    ) -> Result<(), Error> {
        if info.app_id.is_empty() {
            return Err(Error::Invalid("The backup has no app identifier."));
        }
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            if account.account_id != plan.owner_id { return Err(Error::Unauthorized); }
            // Consume this slot before counting other reservations. Any failure rolls back both writes.
            let changed = self.db.collection::<Document>("rustShellBackups").update_one(doc! {
                "_id": &plan.id, "accountId": &account.account_id, "state": BackupState::Restoring,
                "restoreGrainId": &plan.grain_id, "expires": {"$gt": DateTime::now()},
            }, doc! {"$set": {"state": BackupState::Cleanup}, "$unset": {"restoreGrainId": ""}})
                .session(&mut *tx).await.map_err(storage_error("restores.publish_restore"))?;
            if changed.modified_count != 1 { return Err(Error::BackupUnavailable); }
            self.check_restore_policy(tx, account).await?;
            super::dev_packages::fence_publication(&self.db, tx, &info.app_id).await?;
            let dev = self.db.collection::<Document>("devpackages")
                .find_one(doc! {"appId": &info.app_id})
                .sort(doc! {"_id":1})
                .projection(doc! {"manifest.appVersion":1})
                .session(&mut *tx).await.map_err(storage_error("restores.publish_restore"))?;
            let (package, version) = if let Some(dev) = dev {
                (super::dev_packages::package_id(&dev)?.to_owned(), number(&dev, "manifest.appVersion")?)
            } else {
                let action = self.db.collection::<Document>("userActions")
                    .find_one_and_update(doc! {"appId": &info.app_id, "userId": &account.account_id},
                        doc! {"$inc":{"rustShellCreateRevision":1}})
                    .projection(doc! {"packageId":1, "appVersion":1})
                    .session(&mut *tx).await.map_err(storage_error("restores.publish_restore"))?
                    .ok_or(Error::Invalid("Install this backup's app before restoring it."))?;
                let id = action.get_str("packageId").ok().filter(|id| !id.is_empty())
                    .ok_or(Error::Invalid("Installed action has no package identifier."))?;
                (id.to_owned(), number(&action, "appVersion")?)
            };
            if version < info.app_version { return Err(Error::Invalid("Update the installed app before restoring this backup.")); }
            let identity = if !info.owner_identity_id.is_empty() { info.owner_identity_id.clone() }
                else { let old = string(&account.user, "profile.identicon"); if old.is_empty() { random_id()? } else { old } };
            let users = info.users.iter().map(|user| doc! {
                "identityId": &user.identity_id, "credentialIds": &user.credentials,
                "profile": {"displayName": {"defaultText": &user.name, "localizations": user.translations.iter()
                    .map(|(locale,text)| doc! {"locale":locale,"text":text}).collect::<Vec<_>>()},
                    "preferredHandle": &user.handle, "pronouns": &user.pronouns},
            }).collect::<Vec<_>>();
            let mut grain = doc! {
                "_id": &plan.grain_id, "userId": &account.account_id, "appId": &info.app_id,
                "packageId": package, "appVersion": i64::from(version), "title": &info.title,
                "identityId": identity, "private": true, "lastUsed": DateTime::now(), "oldUsers": users,
            };
            if let Some(copy) = copy {
                if copy.grain.app_id != info.app_id {
                    return Err(Error::Invalid("The backup belongs to a different app."));
                }
                self.commit_copy(tx, plan, copy).await?;
                if copy.grain.last_used > 0 {
                    grain.insert("lastUsed", DateTime::from_millis(copy.grain.last_used));
                }
                // Display only. Local storage accounting supplies the authoritative size.
                if copy.grain.size > 0 {
                    grain.insert("transferSize", copy.grain.size);
                }
            }
            self.db.collection::<Document>("grains").insert_one(grain).session(&mut *tx).await.map_err(storage_error("restores.publish_restore"))?;
            Ok(())
        }.await;
        write.finish(result).await
    }
    pub(crate) async fn abandon_restore_claim(&self, plan: &RestorePlan) -> Result<(), Error> {
        // A missing commit acknowledgment is ambiguous. A published grain no
        // longer has a cleanup target and must never be deleted on this path.
        self.db
            .collection::<Document>("rustShellBackups")
            .update_one(
                doc! {"_id":&plan.id,"accountId":&plan.owner_id,
                "state":BackupState::Restoring,"restoreGrainId":&plan.grain_id},
                doc! {"$set":{"state":BackupState::Cleanup}},
            )
            .await
            .map_err(storage_error("restores.abandon_claim"))?;
        Ok(())
    }

    pub async fn restore_cleanup_target(&self, id: &str) -> Result<Option<RestorePlan>, Error> {
        let row = self
            .db
            .collection::<RestoreTarget>("rustShellBackups")
            .find_one(
                doc! {"_id":id,"state":BackupState::Cleanup, "restoreGrainId":{"$exists":true}},
            )
            .await
            .map_err(storage_error("restores.restore_cleanup_target"))?;
        Ok(row.map(|row| RestorePlan {
            id: id.into(),
            owner_id: row.account_id,
            grain_id: row.restore_grain_id,
        }))
    }
}
fn number(doc: &Document, path: &str) -> Result<u32, Error> {
    use mongodb::bson::Bson;
    match super::presentation::at(doc, path) {
        Some(Bson::Int32(n)) => u32::try_from(*n).map_err(|_| unavailable()),
        Some(Bson::Int64(n)) => u32::try_from(*n).map_err(|_| unavailable()),
        Some(Bson::Double(n))
            if n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && n.fract() == 0.0 =>
        {
            Ok(*n as u32)
        }
        _ => Err(unavailable()),
    }
}

#[cfg(test)]
mod tests;
