//! List only active grains owned by the user who authorized the transfer.
use super::{
    presentation::{millis, string},
    sessions::session_key,
    storage_error, Error, Repository,
};
use crate::transfers::{Grain, Item, MAX_GRAINS};
use mongodb::bson::{doc, DateTime, Document};

const COLLECTION: &str = "rustShellTransfers";
const CHANGED: Error = Error::Invalid("The transfer changed. Refresh to see the current transfer.");

// One bounded record per account. Transfer IDs distinguish a replacement queue
// from one still open in another tab. Never serialize the record to the browser.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Transfer {
    #[serde(rename = "_id")]
    pub account: String,
    pub id: String,
    pub expires: DateTime,
    pub data: TransferData,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "direction")]
pub(crate) enum TransferData {
    Send {
        destination: String,
        hash: String,
        grains: Vec<String>,
        login: String,
    },
    Receive {
        source: String,
        token: String,
        items: Vec<Item>,
        revoking: bool,
        revoked: bool,
    },
}

pub(crate) struct TransferCopy {
    pub id: String,
    pub grain: Grain,
}

impl Repository {
    pub(crate) async fn create_transfer(
        &self,
        account: &str,
        data: TransferData,
    ) -> Result<Transfer, Error> {
        let collection = self.db.collection::<Transfer>(COLLECTION);
        collection
            .delete_one(doc! {"_id":account,"expires":{"$lte":DateTime::now()}})
            .await
            .map_err(storage_error("transfer.expire"))?;
        let record = Transfer {
            account: account.to_owned(),
            id: super::random_id(32).map_err(|_| Error::Unavailable)?,
            expires: DateTime::from_millis(DateTime::now().timestamp_millis() + 7_200_000),
            data,
        };
        if let Err(e) = collection.insert_one(&record).await {
            if self.transfer(account).await?.is_some() {
                return Err(CHANGED);
            }
            return Err(storage_error("transfer.create")(e));
        }
        Ok(record)
    }

    pub(crate) async fn transfer(&self, account: &str) -> Result<Option<Transfer>, Error> {
        self.db
            .collection::<Transfer>(COLLECTION)
            .find_one(doc! {"_id":account,"expires":{"$gt":DateTime::now()}})
            .await
            .map_err(storage_error("transfer.read"))
    }

    pub(crate) async fn offer_active(&self, id: &str) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<Document>(COLLECTION)
            .find_one(doc! {"id":id,"data.direction":"Send","expires":{"$gt":DateTime::now()}})
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("transfer.offer"))?
            .is_some())
    }

    pub(crate) async fn revoke_offer(&self, hash: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>(COLLECTION)
            .delete_one(doc! {"data.hash":hash,"data.direction":"Send"})
            .await
            .map_err(storage_error("transfer.revoke"))?;
        Ok(())
    }

    pub(crate) async fn remove_transfer(&self, account: &str, id: &str) -> Result<(), Error> {
        let result = self
            .db
            .collection::<Document>(COLLECTION)
            .delete_one(doc! {"_id":account,"id":id})
            .await
            .map_err(storage_error("transfer.remove"))?;
        if result.deleted_count != 1 {
            return Err(CHANGED);
        }
        Ok(())
    }

    async fn update_incoming(
        &self,
        account: &str,
        id: &str,
        fields: Document,
        condition: Document,
    ) -> Result<(), Error> {
        let mut filter = doc! {"_id":account,"id":id,"expires":{"$gt":DateTime::now()},"data.direction":"Receive"};
        filter.extend(condition);
        let result = self
            .db
            .collection::<Document>(COLLECTION)
            .update_one(filter, doc! {"$set":fields})
            .await
            .map_err(storage_error("transfer.update"))?;
        if result.matched_count != 1 {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(crate) async fn select_transfer(
        &self,
        account: &str,
        id: &str,
        grain: Option<&str>,
        selected: bool,
    ) -> Result<(), Error> {
        let (field, filter) = if let Some(grain) = grain {
            (
                "data.items.$.selected",
                doc! {"data.items.grain._id":grain,"data.revoking":false},
            )
        } else {
            ("data.items.$[].selected", doc! {"data.revoking":false})
        };
        self.update_incoming(account, id, doc! {(field):selected}, filter)
            .await
    }

    pub(crate) async fn retry_transfer(&self, account: &str, id: &str) -> Result<(), Error> {
        self.update_incoming(
            account,
            id,
            doc! {"data.items.$[].error":null},
            doc! {"data.revoking":false},
        )
        .await
    }

    pub(crate) async fn transfer_error(
        &self,
        account: &str,
        id: &str,
        grain: &str,
        message: &str,
    ) -> Result<(), Error> {
        // A missing commit acknowledgement may mean this item already succeeded.
        let filter = doc! {"data.items":{"$elemMatch":{"grain._id":grain,"localId":null}},"data.revoking":false};
        self.update_incoming(account, id, doc! {"data.items.$.error":message}, filter)
            .await
    }

    pub(crate) async fn revoke_transfer(
        &self,
        account: &str,
        id: &str,
        confirmed: bool,
    ) -> Result<(), Error> {
        let mut fields = doc! {"data.revoking":true};
        if confirmed {
            fields.insert("data.revoked", true);
            fields.insert("data.token", "");
        }
        self.update_incoming(account, id, fields, Document::new())
            .await
    }

    pub(super) async fn commit_copy(
        &self,
        tx: &mut mongodb::ClientSession,
        plan: &crate::domain::RestorePlan,
        copy: &TransferCopy,
    ) -> Result<(), Error> {
        // This write and grain publication commit together. Even if a previous
        // commit reply was lost, a second restore cannot publish a duplicate.
        let filter = doc! {"_id":super::hash(&plan.owner_id),"id":&copy.id,"expires":{"$gt":DateTime::now()},
        "data.revoking":false,"data.items":{"$elemMatch":{"grain._id":&copy.grain.id,"localId":null}}};
        let updated = self
            .db
            .collection::<Document>(COLLECTION)
            .update_one(
                filter,
                doc! {"$set":{"data.items.$.localId":&plan.grain_id,"data.items.$.error":null}},
            )
            .session(tx)
            .await
            .map_err(storage_error("transfer.commit"))?;
        if updated.modified_count != 1 {
            return Err(CHANGED);
        }
        Ok(())
    }
}

impl Repository {
    pub(crate) async fn transfer_account(
        &self,
        token: &str,
        accepting: bool,
    ) -> Result<String, Error> {
        let mut tx = self.gateway_snapshot().await?;
        let account = self.snapshot_account(&mut tx, &session_key(token)?).await?;
        if accepting {
            self.check_restore_policy(&mut tx, &account).await?;
        } else if !self.account_is_invited(&mut tx, &account).await? {
            return Err(Error::Forbidden);
        }
        Ok(super::hash(&account.account_id))
    }

    pub(crate) async fn transfer_grains(&self, token: &str) -> Result<Vec<Grain>, Error> {
        let mut tx = self.gateway_snapshot().await?;
        let account = self.snapshot_account(&mut tx, &session_key(token)?).await?;
        if !self.account_is_invited(&mut tx, &account).await? {
            return Err(Error::Forbidden);
        }
        let mut cursor = self.db.collection::<Document>("grains")
            .find(doc!{"userId":&account.account_id,"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(doc!{"appId":1,"appVersion":1,"packageId":1,"title":1,"size":1,"lastUsed":1})
            .sort(doc!{"lastUsed":-1}).limit((MAX_GRAINS+1) as i64)
            .session(&mut tx).await.map_err(storage_error("transfer.list"))?;
        let mut grains = Vec::new();
        while let Some(row) = cursor.next(&mut tx).await {
            let row = row.map_err(storage_error("transfer.list"))?;
            if grains.len() == MAX_GRAINS {
                return Err(Error::Invalid("Too many grains for one transfer."));
            }
            let number = |key: &str| {
                row.get_i64(key)
                    .or_else(|_| row.get_i32(key).map(i64::from))
                    .or_else(|_| row.get_f64(key).map(|n| n as i64))
                    .unwrap_or_default()
            };
            grains.push(Grain {
                id: string(&row, "_id"),
                title: string(&row, "title"),
                app_id: string(&row, "appId"),
                app_version: number("appVersion"),
                package_id: string(&row, "packageId"),
                size: number("size"),
                last_used: millis(row.get("lastUsed")).unwrap_or_default(),
            });
        }
        Ok(grains)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn transfer_publication_survives_unknown_commit_and_rejects_replay() {
        use crate::repository::{BackupInfo, BackupState};
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let token = repo
            .login_with_dev_account("Bob", true, None)
            .await
            .unwrap()
            .token;
        let owner = repo.authorize(&token).await.unwrap().account_id;
        let account = repo.transfer_account(&token, true).await.unwrap();
        repo.db
            .collection::<Document>("userActions")
            .insert_one(doc! {"userId":&owner,"appId":"notes","packageId":"pkg","appVersion":1})
            .await
            .unwrap();
        let grain = Grain {
            id: "original".into(),
            title: "Notes".into(),
            app_id: "notes".into(),
            app_version: 1,
            package_id: "pkg".into(),
            size: 4321,
            last_used: 1234,
        };
        let queue = || TransferData::Receive {
            source: "https://peer.test".into(),
            token: "grant".into(),
            items: vec![Item {
                grain: grain.clone(),
                selected: true,
                local_id: None,
                error: None,
            }],
            revoking: false,
            revoked: false,
        };
        let record = repo.create_transfer(&account, queue()).await.unwrap();
        let copy = TransferCopy {
            id: record.id.clone(),
            grain: grain.clone(),
        };
        let info = BackupInfo {
            app_id: "notes".into(),
            app_version: 1,
            title: "Notes".into(),
            owner_identity_id: "owner".into(),
            users: vec![],
        };
        let prepare = || async {
            let upload = repo.prepare_restore(&token).await.unwrap();
            repo.advance_restore(
                &token,
                &upload,
                BackupState::AwaitingUpload,
                BackupState::Receiving,
            )
            .await
            .unwrap();
            repo.advance_restore(
                &token,
                &upload,
                BackupState::Receiving,
                BackupState::Uploaded,
            )
            .await
            .unwrap();
            repo.claim_restore(&token, &upload).await.unwrap()
        };
        let plan = prepare().await;
        let admin = repo.db.client().database("admin");
        admin.run_command(doc! {"configureFailPoint":"failCommand","mode":"alwaysOn","data":{
            "failCommands":["commitTransaction"],"writeConcernError":{"code":64,"errmsg":"uncertain acknowledgement"},
            "errorLabels":["UnknownTransactionCommitResult"]
        }}).await.unwrap();
        let outcome = repo
            .publish_restore(&token, &plan, &info, Some(&copy))
            .await;
        admin
            .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
            .await
            .unwrap();
        assert!(
            matches!(outcome,Err(Error::Storage(e)) if e.kind==crate::repository::error::StorageFailureKind::CommitUnknown)
        );
        repo.abandon_restore_claim(&plan).await.unwrap();
        let TransferData::Receive { items, .. } =
            repo.transfer(&account).await.unwrap().unwrap().data
        else {
            panic!()
        };
        assert_eq!(items[0].local_id.as_ref(), Some(&plan.grain_id));
        assert!(repo
            .transfer_error(&account, &copy.id, "original", "late")
            .await
            .is_err());
        let duplicate = prepare().await;
        assert!(repo
            .publish_restore(&token, &duplicate, &info, Some(&copy))
            .await
            .is_err());
        let grains = repo.db.collection::<Document>("grains");
        assert_eq!(
            grains
                .count_documents(doc! {"userId":&owner})
                .await
                .unwrap(),
            1
        );
        let restored = grains
            .find_one(doc! {"_id":&plan.grain_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            restored
                .get_datetime("lastUsed")
                .unwrap()
                .timestamp_millis(),
            1234
        );
        assert_eq!(restored.get_i64("transferSize").unwrap(), 4321);
        repo.remove_transfer(&account, &copy.id).await.unwrap();
        let replacement = repo.create_transfer(&account, queue()).await.unwrap();
        assert!(repo.remove_transfer(&account, &copy.id).await.is_err());
        assert!(repo
            .select_transfer(&account, &copy.id, None, false)
            .await
            .is_err());
        repo.revoke_transfer(&account, &replacement.id, false)
            .await
            .unwrap();
        let cancelled = TransferCopy {
            id: replacement.id,
            grain,
        };
        assert!(repo
            .publish_restore(&token, &duplicate, &info, Some(&cancelled))
            .await
            .is_err());
        assert_eq!(
            grains
                .count_documents(doc! {"userId":&owner})
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn transfer_scope_follows_grain_ownership_and_membership() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let token = repo
            .login_with_dev_account("Bob", true, None)
            .await
            .unwrap()
            .token;
        let id = repo.authorize(&token).await.unwrap().account_id;
        assert_eq!(
            repo.transfer_account(&token, false).await.unwrap(),
            repo.session(&token).await.unwrap().account.key
        );
        repo.db.collection::<Document>("grains").insert_many([
            doc!{"_id":"mine","userId":&id,"title":"Mine","lastUsed":mongodb::bson::DateTime::from_millis(1234)},
            doc!{"_id":"theirs","userId":"other"},
            doc!{"_id":"deleted","userId":&id,"trashed":true},
            doc!{"_id":"suspended","userId":&id,"suspended":true},
        ]).await.unwrap();
        let grains = repo.transfer_grains(&token).await.unwrap();
        assert_eq!(grains.len(), 1);
        assert_eq!(grains[0].id, "mine");
        assert_eq!(grains[0].last_used, 1234);
        repo.db
            .collection::<Document>("users")
            .update_one(doc! {"_id":id}, doc! {"$unset":{"signupKey":1}})
            .await
            .unwrap();
        assert!(matches!(
            repo.transfer_account(&token, false).await,
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            repo.transfer_account(&token, true).await,
            Err(Error::RestoreInvitationRequired)
        ));
        assert!(matches!(
            repo.transfer_grains(&token).await,
            Err(Error::Forbidden)
        ));
        assert!(repo.transfer_grains("").await.is_err());
    }
}
