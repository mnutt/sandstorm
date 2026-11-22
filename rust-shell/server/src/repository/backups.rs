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

use crate::domain::{BackupInfo, BackupPlan, BackupUser};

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
impl Repository {
    pub async fn prepare_backup(&self, token: &str, grain_id: &str) -> Result<BackupPlan, Error> {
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
                .session(&mut *tx)
                .await
                .map_err(storage_error("backups.prepare_backup"))?
                .ok_or(Error::BackupOwnerRequired)?;
            let mut users = grain
                .get_array("oldUsers")
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Bson::as_document)
                .map(old_user)
                .collect::<Vec<_>>();
            let tokens = self
                .db
                .collection::<Document>("apiTokens")
                .find(doc! {"grainId":grain_id,"owner.user.identityId":{"$exists":true}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("backups.prepare_backup"))?
                .stream(&mut *tx)
                .try_collect::<Vec<_>>()
                .await
                .map_err(storage_error("backups.prepare_backup"))?;
            let mut identities = std::collections::BTreeMap::new();
            for token in tokens {
                identities.insert(
                    string(&token, "owner.user.accountId"),
                    string(&token, "owner.user.identityId"),
                );
            }
            let accounts = self
                .db
                .collection::<Document>("users")
                .find(doc! {"_id":{"$in":identities.keys().collect::<Vec<_>>()}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("backups.prepare_backup"))?
                .stream(&mut *tx)
                .try_collect::<Vec<_>>()
                .await
                .map_err(storage_error("backups.prepare_backup"))?;
            for user in accounts {
                users.push(BackupUser {
                    identity_id: identities.remove(&string(&user, "_id")).unwrap_or_default(),
                    credentials: user
                        .get_array("loginCredentials")
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Bson::as_document)
                        .map(|c| string(c, "id"))
                        .collect(),
                    name: string(&user, "profile.name"),
                    translations: Vec::new(),
                    handle: string(&user, "profile.handle"),
                    pronouns: string(&user, "profile.pronoun"),
                });
            }
            let version = match grain.get("appVersion") {
                Some(Bson::Int32(n)) => u32::try_from(*n).map_err(|_| unavailable())?,
                Some(Bson::Int64(n)) => u32::try_from(*n).map_err(|_| unavailable())?,
                Some(Bson::Double(n))
                    if n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && n.fract() == 0.0 =>
                {
                    *n as u32
                }
                None => 0,
                _ => return Err(unavailable()),
            };
            let info = BackupInfo {
                app_id: string(&grain, "appId"),
                app_version: version,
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
                info,
            })
        }
        .await;
        write.finish(outcome).await
    }

    pub async fn ready_backup(&self, token: &str, plan: &BackupPlan) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome=async {
            if account.account_id!=plan.owner_id || self.db.collection::<Document>("grains")
                .find_one(doc! {"_id":&plan.grain_id,"userId":&account.account_id})
                .session(&mut *tx).await.map_err(storage_error("backups.ready_backup"))?.is_none() { return Err(Error::BackupOwnerRequired); }
            let result=self.db.collection::<Document>("rustShellBackups").update_one(
                doc! {"_id":&plan.id,"accountId":&account.account_id,"state":BackupState::Preparing,"expires":{"$gt":DateTime::now()}},
                doc! {"$set":{"state":BackupState::Ready}}).session(&mut *tx).await.map_err(storage_error("backups.ready_backup"))?;
            if result.modified_count!=1 { return Err(Error::BackupUnavailable); }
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
    pub async fn backup_cleanup(&self) -> Result<(Vec<String>, Option<i64>), Error> {
        let backups = self.db.collection::<BackupRecord>("rustShellBackups");
        backups
            .update_many(
                doc! {"expires":{"$lte":DateTime::now()},"state":{"$ne":BackupState::Cleanup}},
                doc! {"$set":{"state":BackupState::Cleanup}},
            )
            .await
            .map_err(storage_error("backups.backup_cleanup"))?;
        let rows = backups
            .find(doc! {"state":BackupState::Cleanup})
            .await
            .map_err(storage_error("backups.backup_cleanup"))?
            .try_collect::<Vec<_>>()
            .await
            .map_err(storage_error("backups.backup_cleanup"))?;
        let next = backups
            .find_one(doc! {"state":{"$ne":BackupState::Cleanup}})
            .sort(doc! {"expires":1})
            .await
            .map_err(storage_error("backups.backup_cleanup"))?
            .map(|d| d.expires.timestamp_millis());
        Ok((rows.into_iter().map(|d| d.id).collect(), next))
    }
}
