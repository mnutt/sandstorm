//! List only active grains owned by the user who authorized the transfer.
use super::{
    presentation::{millis, string},
    sessions::session_key,
    storage_error, Error, Repository,
};
use crate::transfers::{Grain, MAX_GRAINS};
use mongodb::bson::{doc, Document};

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
