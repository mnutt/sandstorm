use super::{storage_error, BackupState, DateTime, Document, Error, Repository};
use mongodb::bson::doc;

pub(crate) struct UploadAdmission {
    account: String,
    pub deadline: i64,
}

impl Repository {
    pub async fn cancel_restore_upload(&self, token: &str, id: &str) -> Result<(), Error> {
        crate::repository::writes::retry_aborted(|| async {
            let mut write = self.begin_write(token).await?;
            let (tx, account) = write.parts();
            let result = self.db.collection::<Document>("rustShellBackups")
                .update_one(doc! {"_id":id, "accountId":&account.account_id,
                    "state":{"$in":[BackupState::AwaitingUpload,BackupState::Receiving,BackupState::Uploaded]}},
                    doc! {"$set":{"state":BackupState::Cleanup}})
                .session(tx).await.map(|_| ()).map_err(storage_error("restores.cancel"));
            write.finish(result).await
        }).await?;
        self.upload_changes
            .notify(&format!("rustShellBackups/{id}"));
        Ok(())
    }

    // Subscribe before the first read. Cancellation, logout and suspension
    // interrupt an idle body without polling Mongo or waking other uploads.
    pub(crate) async fn wait_upload_end(
        &self,
        token: &str,
        id: &str,
        admission: &UploadAdmission,
    ) -> Error {
        let mut record = self
            .upload_changes
            .subscribe(&format!("rustShellBackups/{id}"));
        let mut login = self.upload_changes.subscribe(&format!(
            "rustShellLinkedSessions/{}",
            crate::repository::hash(token)
        ));
        let mut user = self
            .upload_changes
            .subscribe(&format!("users/{}", admission.account));
        loop {
            if !self.grain_session_changes.borrow().ready {
                return Error::Unavailable;
            }
            let current = match self.authorize(token).await {
                Ok(account) if account.account_id == admission.account => account,
                Ok(_) => return Error::Unauthorized,
                Err(e) => return e,
            };
            let row = self
                .db
                .collection::<Document>("rustShellBackups")
                .find_one(doc! {
                    "_id":id, "accountId":&admission.account, "state":BackupState::Receiving
                })
                .projection(doc! {"expires":1})
                .await;
            let expires = match row {
                Ok(Some(row)) => row
                    .get_datetime("expires")
                    .map(|date| date.timestamp_millis())
                    .unwrap_or(0),
                Ok(None) => return Error::BackupUnavailable,
                Err(e) => return storage_error("restores.watch_upload")(e),
            };
            let until = expires.min(current.expires).min(admission.deadline);
            let remaining = until.saturating_sub(DateTime::now().timestamp_millis());
            if remaining <= 0 {
                return Error::BackupUnavailable;
            }
            tokio::select! {
                _ = record.changes.changed() => {},
                _ = login.changes.changed() => {},
                _ = user.changes.changed() => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)) => return Error::BackupUnavailable,
            }
        }
    }

    pub(crate) async fn advance_restore(
        &self,
        token: &str,
        id: &str,
        from: BackupState,
        to: BackupState,
    ) -> Result<UploadAdmission, Error> {
        crate::repository::writes::retry_aborted(|| self.advance_restore_once(token, id, from, to))
            .await
    }

    async fn advance_restore_once(
        &self,
        token: &str,
        id: &str,
        from: BackupState,
        to: BackupState,
    ) -> Result<UploadAdmission, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            let changed = self
                .db
                .collection::<Document>("rustShellBackups")
                .find_one_and_update(
                    doc! {
                        "_id": id, "accountId": &account.account_id, "state": from,
                        "expires": {"$gt": DateTime::now()},
                    },
                    doc! {"$set": {"state": to}},
                )
                .projection(doc! {"expires":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("restores.advance_restore"))?;
            let row = changed.ok_or(Error::BackupUnavailable)?;
            let expires = row
                .get_datetime("expires")
                .map_err(|_| Error::BackupUnavailable)?;
            Ok(UploadAdmission {
                account: account.account_id.clone(),
                deadline: expires.timestamp_millis().min(account.expires),
            })
        }
        .await;
        write.finish(result).await
    }
    pub(crate) async fn abandon_receiving_upload(&self, id: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("rustShellBackups")
            .update_one(
                doc! {"_id":id,"state":BackupState::Receiving},
                doc! {"$set":{"state":BackupState::Cleanup}},
            )
            .await
            .map_err(storage_error("restores.abandon_upload"))?;
        Ok(())
    }
}
