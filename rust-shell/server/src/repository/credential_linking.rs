//! Publish an already-verified credential link atomically with demo conversion
//! and unused-account replacement. Provider verification stays outside storage.
use super::{
    error::storage_error,
    presentation::{at, string},
    Error, Repository,
};
use crate::{domain::VerifiedCredential, read_model::AccountSettings};
use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    options::ReturnDocument,
    ClientSession,
};

impl Repository {
    async fn retire_unused_credential_account(
        &self,
        credential: &str,
        target: &str,
        tx: &mut ClientSession,
    ) -> Result<(), Error> {
        let users = self.db.collection::<Document>("users");
        let Some(old) = users
            .find_one(doc! {"loginCredentials.id":credential,"_id":{"$ne":target}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.old_account"))?
        else {
            return Ok(());
        };
        let id = string(&old, "_id");
        let unused = old
            .get_array("loginCredentials")
            .is_ok_and(|v| v.len() == 1)
            && old
                .get_array("nonloginCredentials")
                .is_ok_and(Vec::is_empty)
            && match old.get("plan") {
                None | Some(Bson::Null) => true,
                Some(Bson::String(plan)) => plan.is_empty() || plan == "free",
                _ => false,
            }
            && match at(&old, "payments.id") {
                None | Some(Bson::Null) => true,
                Some(Bson::String(id)) => id.is_empty(),
                _ => false,
            };
        if !unused {
            return Err(Error::Invalid(
                "This credential already logs into another account.",
            ));
        }
        for (collection, query) in [
            ("grains", doc! {"userId":&id}),
            (
                "apiTokens",
                doc! {"$or":[{"accountId":&id},{"owner.user.accountId":&id}]},
            ),
            ("contacts", doc! {"ownerId":&id}),
        ] {
            if self
                .db
                .collection::<Document>(collection)
                .find_one(query)
                .session(&mut *tx)
                .await
                .map_err(storage_error("credential.old_account_references"))?
                .is_some()
            {
                return Err(Error::Invalid(
                    "This credential already logs into another account.",
                ));
            }
        }
        users
            .delete_one(doc! {"_id":&id})
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.retire_account"))?;
        // Backend.deleteUser is explicitly a no-op: C++ stores no per-user data.
        // Deleting the account invalidates both Meteor and Rust linked logins.
        Ok(())
    }
    #[cfg(test)]
    pub async fn link_verified_credential(
        &self,
        token: &str,
        verified: &VerifiedCredential,
    ) -> Result<AccountSettings, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .link_credential_in_transaction(account, verified, tx)
            .await;
        write.finish(outcome).await
    }
    pub(super) async fn link_credential_in_transaction(
        &self,
        account: &super::sessions::Account,
        verified: &VerifiedCredential,
        tx: &mut ClientSession,
    ) -> Result<AccountSettings, Error> {
        if account.account_id != verified.account_id || verified.id.is_empty() {
            return Err(Error::Unauthorized);
        }
        let users = self.db.collection::<Document>("users");
        let linked = |field| {
            account
                .user
                .get_array(field)
                .into_iter()
                .flatten()
                .any(|v| {
                    v.as_document()
                        .is_some_and(|v| v.get_str("id").ok() == Some(verified.id.as_str()))
                })
        };
        if linked("loginCredentials") || linked("nonloginCredentials") {
            return Err(Error::Invalid(
                "This credential is already linked to your account.",
            ));
        }
        let demo = account.user.contains_key("expires");
        if demo && !self.allow_uninvited {
            return Err(Error::Invalid(
                "This server does not allow demo accounts to upgrade.",
            ));
        }
        let credential=users.find_one_and_update(doc!{"_id":&verified.id,"loginCredentials":{"$exists":false},"profile":{"$type":"object"}},
                doc!{"$inc":{"rustShellWriteRevision":1}}).return_document(ReturnDocument::After)
                .session(&mut *tx).await.map_err(storage_error("credential.guard"))?
                .ok_or(Error::Invalid("Credential is no longer available."))?;
        if credential.contains_key("suspended") {
            return Err(Error::Unauthorized);
        }
        self.retire_unused_credential_account(&verified.id, &account.account_id, tx)
            .await?;
        if users
            .find_one(doc! {"loginCredentials.id":&verified.id,"_id":{"$ne":&account.account_id}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.login_owner"))?
            .is_some()
        {
            return Err(Error::Invalid(
                "This credential already logs into another account.",
            ));
        }
        let shared = users
            .find_one(
                doc! {"nonloginCredentials.id":&verified.id,"_id":{"$ne":&account.account_id}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.shared"))?
            .is_some();
        if demo && shared {
            return Err(Error::Invalid(
                "A demo account cannot upgrade using a credential shared with another account.",
            ));
        }
        let field = if verified.allow_login && !shared {
            "loginCredentials"
        } else {
            "nonloginCredentials"
        };
        let mut user = users
            .find_one_and_update(
                doc! {"_id":&account.account_id},
                doc! {"$addToSet":{field:{"id":&verified.id}}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.link"))?
            .ok_or(Error::Unauthorized)?;
        if demo {
            let demo_id = account
                .user
                .get_array("loginCredentials")
                .into_iter()
                .flatten()
                .chain(
                    account
                        .user
                        .get_array("nonloginCredentials")
                        .into_iter()
                        .flatten(),
                )
                .find_map(|v| v.as_document()?.get_str("id").ok())
                .ok_or(Error::Unauthorized)?;
            let now = DateTime::now().timestamp_millis();
            users
                .update_one(
                    doc! {"_id":demo_id},
                    doc! {"$unset":{"expires":1},"$set":{"upgradedFromDemo":now}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("credential.demo"))?;
            let profile = mongodb::bson::serialize_to_document(&verified.profile)
                .map_err(|_| Error::Invalid("Invalid credential profile."))?;
            user=users.find_one_and_update(doc!{"_id":&account.account_id},doc!{
                    "$unset":{"expires":1},"$set":{"upgradedFromDemo":now,"profile":profile},
                    "$pull":{"loginCredentials":{"id":demo_id}},"$addToSet":{"nonloginCredentials":{"id":demo_id}}
                }).return_document(ReturnDocument::After).session(&mut *tx).await.map_err(storage_error("credential.upgrade_demo"))?
                    .ok_or(Error::Unauthorized)?;
            // sendReferralProgramNotification() in the existing shell is obsolete/no-op.
        }
        self.account_settings_projection(&user, tx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn received_share_prevents_retirement_of_free_account() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let users = repo.db.collection::<Document>("users");
        users.insert_one(doc! {"_id":"old","plan":"free","loginCredentials":[{"id":"cred"}],"nonloginCredentials":[]}).await.unwrap();
        let grants = repo.db.collection::<Document>("apiTokens");
        grants
            .insert_one(
                doc! {"_id":"share","accountId":"issuer","owner":{"user":{"accountId":"old"}}},
            )
            .await
            .unwrap();
        let mut tx = repo.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        assert!(matches!(
            repo.retire_unused_credential_account("cred", "new", &mut tx)
                .await,
            Err(Error::Invalid(_))
        ));
        // Commit even on rejection to verify the guard preceded any deletion.
        tx.commit_transaction().await.unwrap();
        assert!(users.find_one(doc! {"_id":"old"}).await.unwrap().is_some());
        grants.delete_one(doc! {"_id":"share"}).await.unwrap();
        tx.start_transaction().await.unwrap();
        repo.retire_unused_credential_account("cred", "new", &mut tx)
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(users.find_one(doc! {"_id":"old"}).await.unwrap().is_none());
    }
}
