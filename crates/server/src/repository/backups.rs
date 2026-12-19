//! Native backup authority is private to Rust, never a legacy file-token bearer.
use super::error::storage_error;
use super::records::{BackupRecord, BackupState, DownloadRecord};
use super::{
    grain_management::validate_id,
    presentation::{at, string},
    unavailable, Error, Repository,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, DateTime, Document};

pub const BACKUP_LIFETIME_MS: i64 = 120 * 60 * 1000;

use crate::domain::{BackupInfo, BackupPlan, BackupSource, BackupUser};

fn texts(value: Option<&Bson>) -> Vec<String> {
    value
        .and_then(Bson::as_array)
        .into_iter()
        .flatten()
        .filter_map(Bson::as_str)
        .map(str::to_owned)
        .collect()
}
fn old_user(user: &Document) -> BackupUser {
    BackupUser {
        identity_id: string(user, "identityId"),
        credentials: texts(user.get("credentialIds")),
        name: string(user, "profile.displayName.defaultText"),
        translations: at(user, "profile.displayName.localizations")
            .and_then(Bson::as_array)
            .into_iter()
            .flatten()
            .filter_map(Bson::as_document)
            .map(|l| (string(l, "locale"), string(l, "text")))
            .collect(),
        handle: string(user, "profile.preferredHandle"),
        pronouns: string(user, "profile.pronouns"),
    }
}
fn backup_version(value: Option<&Bson>) -> Result<u32, Error> {
    Ok(match value {
        Some(Bson::Int32(n)) => u32::try_from(*n).map_err(|_| unavailable())?,
        Some(Bson::Int64(n)) => u32::try_from(*n).map_err(|_| unavailable())?,
        Some(Bson::Double(n))
            if n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && n.fract() == 0.0 =>
        {
            *n as u32
        }
        None => 0,
        _ => return Err(unavailable()),
    })
}

impl Repository {
    async fn backup_source(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &Document,
    ) -> Result<BackupSource, Error> {
        if grain.contains_key("rustPendingUpgrade") {
            return Err(Error::BackupUnavailable);
        }
        let dev_mount = self.db.collection::<Document>("devpackages")
            .find_one(doc! {"appId":string(grain, "appId")})
            .sort(doc! {"_id":1})
            .projection(doc! {"rustMountId":1, "rustViewRevision":1, "timestamp":1, "manifest.appVersion":1})
            .session(tx).await.map_err(storage_error("backups.dev_mount"))?;
        Ok(BackupSource {
            package_id: grain
                .get("packageId")
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(unavailable))
                .transpose()?,
            generation: super::installation_upgrade::upgrade_generation(grain)?,
            version: backup_version(grain.get("appVersion"))?,
            dev_mount,
        })
    }

    pub async fn prepare_backup(&self, token: &str, grain_id: &str) -> Result<BackupPlan, Error> {
        crate::repository::writes::retry_aborted(|| self.prepare_backup_once(token, grain_id)).await
    }

    async fn prepare_backup_once(&self, token: &str, grain_id: &str) -> Result<BackupPlan, Error> {
        validate_id(grain_id)?;
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| unavailable())?;
        let id = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let grain = self
                .db
                .collection::<Document>("grains")
                .find_one(doc! {"_id":grain_id,"userId":&account.account_id})
                .projection(doc! {"appId":1,"appVersion":1,"packageId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1,"title":1,"identityId":1,"oldUsers":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("backups.prepare_backup"))?
                .ok_or(Error::BackupOwnerRequired)?;
            let source = self.backup_source(tx, &grain).await?;
            let mut users = grain
                .get_array("oldUsers")
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Bson::as_document)
                .map(old_user)
                .collect::<Vec<_>>();
            let mut tokens = self.db.collection::<Document>("apiTokens")
                .find(doc! {"grainId":grain_id,"owner.user.identityId":{"$exists":true}})
                .projection(doc! {"_id":0,"owner.user.accountId":1,"owner.user.identityId":1})
                .session(&mut *tx).await.map_err(storage_error("backups.prepare_backup"))?;
            let mut identities = std::collections::BTreeMap::new();
            while let Some(token) = tokens.next(&mut *tx).await.transpose()
                .map_err(storage_error("backups.prepare_backup"))? {
                identities.insert(string(&token,"owner.user.accountId"),string(&token,"owner.user.identityId"));
            }
            let mut accounts = self.db.collection::<Document>("users")
                .find(doc! {"_id":{"$in":identities.keys().collect::<Vec<_>>()}})
                .projection(doc! {"loginCredentials.id":1,"profile.name":1,"profile.handle":1,"profile.pronoun":1})
                .session(&mut *tx).await.map_err(storage_error("backups.prepare_backup"))?;
            while let Some(user) = accounts.next(&mut *tx).await.transpose()
                .map_err(storage_error("backups.prepare_backup"))? {
                users.push(BackupUser {
                    identity_id: identities.remove(&string(&user, "_id")).unwrap_or_default(),
                    credentials: user.get_array("loginCredentials").ok().into_iter().flatten()
                        .filter_map(Bson::as_document).map(|c| string(c,"id")).collect(),
                    name: string(&user,"profile.name"),
                    translations: Vec::new(),
                    handle: string(&user,"profile.handle"),
                    pronouns: string(&user,"profile.pronoun"),
                });
            }
            let mounted_version = source.dev_mount.as_ref()
                .and_then(|dev| at(dev,"manifest.appVersion"));
            let info = BackupInfo {
                app_id: string(&grain, "appId"),
                app_version: source.version.max(backup_version(mounted_version)?),
                title: string(&grain, "title"),
                owner_identity_id: string(&grain, "identityId"),
                users,
            };
            self.db
                .collection::<BackupRecord>("rustShellBackups")
                .insert_one(BackupRecord {
                    id: id.clone(),
                    account_id: account.account_id.clone(),
                    grain_id: Some(grain_id.into()),
                    name: Some(info.title.clone()),
                    state: BackupState::Preparing,
                    expires: DateTime::from_millis(
                        DateTime::now().timestamp_millis() + BACKUP_LIFETIME_MS,
                    ),
                    restore_grain_id: None,
                })
                .session(&mut *tx)
                .await
                .map_err(storage_error("backups.prepare_backup"))?;

            Ok(BackupPlan {
                id,
                grain_id: grain_id.into(),
                owner_id: account.account_id.clone(),
                source,
                info,
            })
        }
        .await;
        write.finish(outcome).await
    }

    pub(crate) async fn admit_backup(&self, token: &str, plan: &BackupPlan) -> Result<(), Error> {
        super::writes::retry_aborted(|| self.check_preparing_backup(token, plan, false)).await
    }

    pub async fn ready_backup(&self, token: &str, plan: &BackupPlan) -> Result<(), Error> {
        super::writes::retry_aborted(|| self.check_preparing_backup(token, plan, true)).await
    }

    async fn check_preparing_backup(
        &self,
        token: &str,
        plan: &BackupPlan,
        publish: bool,
    ) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            if account.account_id != plan.owner_id {
                return Err(Error::BackupOwnerRequired);
            }
            let grain = self.db.collection::<Document>("grains")
                .find_one(doc! {"_id":&plan.grain_id, "userId":&plan.owner_id})
                .projection(doc! {"appId":1,"appVersion":1,"packageId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1})
                .session(&mut *tx).await.map_err(storage_error("backups.check_source"))?
                .ok_or(Error::BackupOwnerRequired)?;
            if string(&grain, "appId") != plan.info.app_id
                || self.backup_source(tx, &grain).await? != plan.source {
                return Err(Error::BackupUnavailable);
            }
            let filter = doc! {"_id":&plan.id, "grainId":&plan.grain_id, "accountId":&plan.owner_id,
                "state":BackupState::Preparing,"expires":{"$gt":DateTime::now()}};
            let backups = self.db.collection::<Document>("rustShellBackups");
            let preparing = if publish {
                backups.update_one(filter, doc! {"$set":{"state":BackupState::Ready}})
                    .session(&mut *tx).await.map_err(storage_error("backups.publish"))?.modified_count == 1
            } else {
                backups.find_one(filter).projection(doc! {"_id":1})
                    .session(&mut *tx).await.map_err(storage_error("backups.admit"))?.is_some()
            };
            if !preparing { return Err(Error::BackupUnavailable); }
            Ok(())
        }.await;
        write.finish(outcome).await
    }

    pub async fn backup_download(
        &self,
        token: &str,
        id: &str,
        consume: bool,
    ) -> Result<String, Error> {
        crate::repository::writes::retry_aborted(|| self.backup_download_once(token, id, consume))
            .await
    }

    async fn backup_download_once(
        &self,
        token: &str,
        id: &str,
        consume: bool,
    ) -> Result<String, Error> {
        if !crate::backup::valid_id(id) {
            return Err(Error::BackupUnavailable);
        }
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome=async {
            let query=doc! {"_id":id,"accountId":&account.account_id,"state":BackupState::Ready,"expires":{"$gt":DateTime::now()}};
            let backups=self.db.collection::<DownloadRecord>("rustShellBackups");
            let row=backups.find_one(query.clone()).session(&mut *tx).await.map_err(storage_error("backups.backup_download"))?.ok_or(Error::BackupUnavailable)?;
            if consume {
                backups.update_one(query,doc! {"$set":{"state":BackupState::Cleanup}}).session(&mut *tx).await.map_err(storage_error("backups.backup_download"))?;
            }

            Ok(row.name)
        }.await;
        write.finish(outcome).await
    }

    pub async fn abandon_backup(&self, id: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("rustShellBackups")
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"state":BackupState::Cleanup}},
            )
            .await
            .map_err(storage_error("backups.abandon_backup"))?;
        Ok(())
    }
    pub async fn finish_backup_cleanup(&self, id: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("rustShellBackups")
            .delete_one(doc! {"_id":id,"state":BackupState::Cleanup})
            .await
            .map_err(storage_error("backups.finish_backup_cleanup"))?;
        Ok(())
    }
    pub(crate) async fn backup_cleanup_page(
        &self,
        after: Option<&str>,
        cutoff: i64,
    ) -> Result<super::CleanupPage<String>, Error> {
        use super::cleanup_deadlines::DeadlineQueue;
        let projection = doc! {"state":1,"accountId":1,"restoreGrainId":1,"expires":1};
        let due = after.and_then(|key| key.strip_prefix("due:"));
        if due.is_none() {
            let page = self
                .indexed_cleanup_page(
                    "rustShellBackups",
                    doc! {"state":BackupState::Cleanup},
                    projection,
                    after.and_then(|key| key.strip_prefix("id:")),
                    Some("rust_backup_state_id"),
                )
                .await?;
            let mut page = page.filter_map(cleanup_backup_id);
            page.next = Some(
                page.next
                    .map_or_else(|| "due:".into(), |id| format!("id:{id}")),
            );
            return Ok(page);
        }

        let queue = DeadlineQueue::Backup;
        let page = queue
            .page(self, due.filter(|key| !key.is_empty()), cutoff, projection)
            .await?;
        let mut page = page.filter_map(cleanup_backup_id);
        page.next = page.next.map(|key| format!("due:{key}"));
        if !page.jobs.is_empty() {
            let backups = self.db.collection::<Document>("rustShellBackups");
            let mut expired = queue.filter("$lte", cutoff);
            expired.insert("_id", doc! {"$in":&page.jobs});
            backups
                .update_many(expired, doc! {"$set":{"state":BackupState::Cleanup}})
                .await
                .map_err(storage_error("backups.expire_page"))?;
            // A concurrent renewal can remove a row from the update predicate.
            // Only dispatch archive deletion after confirming cleanup is durable.
            page.jobs = backups
                .find(doc! {"_id":{"$in":&page.jobs},"state":BackupState::Cleanup})
                .projection(doc! {"_id":1})
                .await
                .map_err(storage_error("backups.expired_page"))?
                .try_filter_map(|row| async move { Ok(row.get_str("_id").ok().map(str::to_owned)) })
                .try_collect()
                .await
                .map_err(storage_error("backups.expired_page"))?;
        }
        Ok(page)
    }

    pub(crate) async fn next_backup_deadline(&self, cutoff: i64) -> Result<Option<i64>, Error> {
        super::cleanup_deadlines::DeadlineQueue::Backup
            .next(self, cutoff)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn backup_cleanup(&self) -> Result<(Vec<String>, Option<i64>), Error> {
        let cutoff = DateTime::now().timestamp_millis();
        let mut after = None;
        let mut ids = Vec::new();
        loop {
            let page = self.backup_cleanup_page(after.as_deref(), cutoff).await?;
            ids.extend(page.jobs);
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        Ok((ids, self.next_backup_deadline(cutoff).await?))
    }
}

fn cleanup_backup_id(row: Document) -> Option<String> {
    let id = row.get_str("_id").ok()?;
    if !super::cleanup_backend_id(id)
        || row.get_str("state").is_err()
        || row.get_str("accountId").ok()?.is_empty()
        || row.get_datetime("expires").is_err()
    {
        return None;
    }
    if let Some(target) = row.get("restoreGrainId") {
        if !super::cleanup_backend_id(target.as_str()?) {
            return None;
        }
    }
    Some(id.to_owned())
}

#[cfg(test)]
mod tests;
