//! Durable upload/restore state. Long-running I/O never holds a Mongo transaction.
use super::{
    backups::BACKUP_LIFETIME_MS, presentation::string, unavailable, BackupInfo, Error, Repository,
};
use mongodb::bson::{doc, DateTime, Document};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

#[derive(Default)]
pub(super) struct FileJobs(Mutex<HashMap<String, Weak<AsyncMutex<()>>>>);
pub struct RestorePlan {
    pub id: String,
    pub owner_id: String,
    pub grain_id: String,
}
fn random_id() -> Result<String, Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
impl Repository {
    // The durable state handles restart; this per-file lock prevents local
    // cleanup from overtaking a claimed upload or a not-yet-sent restore RPC.
    fn file_job(&self, id: &str) -> Arc<AsyncMutex<()>> {
        {
            let mut jobs = self.file_jobs.0.lock().unwrap();
            jobs.retain(|_, job| job.strong_count() > 0);
            if let Some(job) = jobs.get(id).and_then(Weak::upgrade) {
                job
            } else {
                let job = Arc::new(AsyncMutex::new(()));
                jobs.insert(id.into(), Arc::downgrade(&job));
                job
            }
        }
    }
    pub async fn lock_file(&self, id: &str) -> OwnedMutexGuard<()> {
        self.file_job(id).lock_owned().await
    }
    pub fn try_lock_file(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        self.file_job(id).try_lock_owned().ok()
    }
    pub async fn prepare_restore(&self, token: &str) -> Result<String, Error> {
        let id = random_id()?;
        let (mut tx, account) = self.begin_write(token).await?;
        let result = async {
            self.check_restore_policy(&mut tx, &account).await?;
            self.db.collection::<Document>("rustShellBackups").insert_one(doc! {
                "_id": &id, "accountId": &account.account_id, "state": "awaitingUpload",
                "expires": DateTime::from_millis(DateTime::now().timestamp_millis() + BACKUP_LIFETIME_MS),
            }).session(&mut tx).await.map_err(|_| unavailable())?;
            self.commit_write(&mut tx, &account).await?;
            Ok(id)
        }.await;
        if result.is_err() {
            let _ = tx.abort_transaction().await;
        }
        result
    }
    pub async fn advance_restore(
        &self,
        token: &str,
        id: &str,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        let (mut tx, account) = self.begin_write(token).await?;
        let result = async {
            let changed = self
                .db
                .collection::<Document>("rustShellBackups")
                .update_one(
                    doc! {
                        "_id": id, "accountId": &account.account_id, "state": from,
                        "expires": {"$gt": DateTime::now()},
                    },
                    doc! {"$set": {"state": to}},
                )
                .session(&mut tx)
                .await
                .map_err(|_| unavailable())?;
            if changed.modified_count != 1 {
                return Err(Error::BackupUnavailable);
            }
            self.commit_write(&mut tx, &account).await
        }
        .await;
        if result.is_err() {
            let _ = tx.abort_transaction().await;
        }
        result
    }
    pub async fn claim_restore(&self, token: &str, id: &str) -> Result<RestorePlan, Error> {
        let grain_id = random_id()?;
        let (mut tx, account) = self.begin_write(token).await?;
        let result = async {
            self.check_restore_policy(&mut tx, &account).await?;
            let changed = self
                .db
                .collection::<Document>("rustShellBackups")
                .update_one(
                    doc! {
                        "_id": id, "accountId": &account.account_id, "state": "uploaded",
                        "expires": {"$gt": DateTime::now()},
                    },
                    doc! {"$set": {"state": "restoring", "restoreGrainId": &grain_id}},
                )
                .session(&mut tx)
                .await
                .map_err(|_| unavailable())?;
            if changed.modified_count != 1 {
                return Err(Error::BackupUnavailable);
            }
            self.commit_write(&mut tx, &account).await?;
            Ok(RestorePlan {
                id: id.into(),
                owner_id: account.account_id,
                grain_id,
            })
        }
        .await;
        if result.is_err() {
            let _ = tx.abort_transaction().await;
        }
        result
    }
    pub async fn publish_restore(
        &self,
        token: &str,
        plan: &RestorePlan,
        info: &BackupInfo,
    ) -> Result<(), Error> {
        if info.app_id.is_empty() {
            return Err(Error::Invalid("The backup has no app identifier."));
        }
        let (mut tx, account) = self.begin_write(token).await?;
        let result = async {
            self.check_restore_policy(&mut tx, &account).await?;
            if account.account_id != plan.owner_id { return Err(Error::Unauthorized); }
            let dev = self.db.collection::<Document>("devPackages").find_one(doc! {"appId": &info.app_id})
                .session(&mut tx).await.map_err(|_| unavailable())?;
            let (package, version) = if let Some(dev) = dev {
                (string(&dev, "packageId"), number(&dev, "manifest.appVersion")?)
            } else {
                let action = self.db.collection::<Document>("userActions").find_one(doc! {"appId": &info.app_id, "userId": &account.account_id})
                    .session(&mut tx).await.map_err(|_| unavailable())?
                    .ok_or(Error::Invalid("Install this backup's app before restoring it."))?;
                (string(&action, "packageId"), number(&action, "appVersion")?)
            };
            if version < info.app_version { return Err(Error::Invalid("Update the installed app before restoring this backup.")); }
            let changed = self.db.collection::<Document>("rustShellBackups").update_one(doc! {
                "_id": &plan.id, "accountId": &account.account_id, "state": "restoring",
                "restoreGrainId": &plan.grain_id, "expires": {"$gt": DateTime::now()},
            }, doc! {"$set": {"state": "cleanup"}, "$unset": {"restoreGrainId": ""}})
                .session(&mut tx).await.map_err(|_| unavailable())?;
            if changed.modified_count != 1 { return Err(Error::BackupUnavailable); }
            let identity = if !info.owner_identity_id.is_empty() { info.owner_identity_id.clone() }
                else { let old = string(&account.user, "profile.identicon"); if old.is_empty() { random_id()? } else { old } };
            let users = info.users.iter().map(|user| doc! {
                "identityId": &user.identity_id, "credentialIds": &user.credentials,
                "profile": {"displayName": {"defaultText": &user.name, "localizations": user.translations.iter()
                    .map(|(locale,text)| doc! {"locale":locale,"text":text}).collect::<Vec<_>>()},
                    "preferredHandle": &user.handle, "pronouns": &user.pronouns},
            }).collect::<Vec<_>>();
            self.db.collection::<Document>("grains").insert_one(doc! {
                "_id": &plan.grain_id, "userId": &account.account_id, "appId": &info.app_id,
                "packageId": package, "appVersion": i64::from(version), "title": &info.title,
                "identityId": identity, "private": true, "size": 0, "lastUsed": DateTime::now(), "oldUsers": users,
            }).session(&mut tx).await.map_err(|_| unavailable())?;
            self.commit_write(&mut tx, &account).await
        }.await;
        if result.is_err() {
            let _ = tx.abort_transaction().await;
        }
        result
    }
    pub async fn restore_cleanup_target(&self, id: &str) -> Result<Option<RestorePlan>, Error> {
        let row = self
            .db
            .collection::<Document>("rustShellBackups")
            .find_one(doc! {"_id":id,"state":"cleanup", "restoreGrainId":{"$exists":true}})
            .await
            .map_err(|_| unavailable())?;
        Ok(row.map(|row| RestorePlan {
            id: id.into(),
            owner_id: string(&row, "accountId"),
            grain_id: string(&row, "restoreGrainId"),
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
