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
            .projection(doc! {"loginCredentials":1,"nonloginCredentials":1,"plan":1,"payments.id":1,"isAdmin":1,"suspended":1,"type":1})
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
            && matches!(old.get("isAdmin"), None | Some(Bson::Boolean(false)))
            && old
                .get("type")
                .is_none_or(|value| value.as_str() == Some("account"))
            && !old.contains_key("suspended")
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
            (
                "rustShellBackups",
                doc! {"accountId":&id, "expires":{"$gt":DateTime::now()}, "state":{"$ne":"cleanup"}},
            ),
        ] {
            if self
                .db
                .collection::<Document>(collection)
                .find_one(query)
                .projection(doc! {"_id":1})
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
        let actions = self.db.collection::<Document>("userActions");
        let packages = actions
            .distinct("packageId", doc! {"userId":&id})
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.action_packages"))?;
        if !packages.is_empty() {
            let defaults = self
                .db
                .collection::<Document>("settings")
                .find_one(doc! {"_id":"preinstalledApps"})
                .projection(doc! {"value.packageId":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("credential.preinstalled"))?
                .unwrap_or_default();
            let default_ids: std::collections::HashSet<_> = defaults
                .get_array("value")
                .into_iter()
                .flatten()
                .filter_map(|app| app.as_document()?.get_str("packageId").ok())
                .collect();
            if packages
                .iter()
                .any(|pkg| !pkg.as_str().is_some_and(|id| default_ids.contains(id)))
            {
                return Err(Error::Invalid("This account has installed applications."));
            }
            actions
                .delete_many(doc! {"userId":&id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("credential.remove_actions"))?;
            self.db
                .collection::<Document>("packages")
                .update_many(
                    doc! {"_id":{"$in":packages},"status":"ready"},
                    doc! {"$set":{"shouldCleanup":true}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("credential.package_cleanup"))?;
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
        if demo && (!self.allow_uninvited || !verified.allow_login) {
            return Err(Error::Invalid(
                "A demo account needs a permitted login credential to upgrade.",
            ));
        }
        let credential=users.find_one_and_update(doc!{"_id":&verified.id,"loginCredentials":{"$exists":false},"type":{"$ne":"account"},"expires":{"$exists":false},"services.demo":{"$exists":false},"profile":{"$type":"object"}},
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
        let mut update = doc! {"$addToSet":{field:{"id":&verified.id}}};
        if demo {
            let now = DateTime::now().timestamp_millis();
            let profile = mongodb::bson::serialize_to_document(&verified.profile)
                .map_err(|_| Error::Invalid("Invalid credential profile."))?;
            update = doc! {"$unset":{"expires":1}, "$set":{"upgradedFromDemo":now,
            "profile":profile, "loginCredentials":[{"id":&verified.id}]}};
            let logins = account
                .user
                .get_array("loginCredentials")
                .map_err(|_| Error::Unauthorized)?;
            match logins.as_slice() {
                [] => {} // Modern demo accounts have no temporary credential.
                [login] => {
                    let id = login
                        .as_document()
                        .and_then(|v| v.get_str("id").ok())
                        .ok_or(Error::Unauthorized)?;
                    let result = users
                        .update_one(
                            doc! {"_id":id,"type":"credential","services.demo":{"$exists":true}},
                            doc! {"$unset":{"expires":1},"$set":{"upgradedFromDemo":now}},
                        )
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("credential.demo"))?;
                    if result.matched_count != 1 {
                        return Err(Error::Unauthorized);
                    }
                    update.insert("$addToSet", doc! {"nonloginCredentials":{"id":id}});
                }
                _ => return Err(Error::Unauthorized),
            }
        }
        let user = users
            .find_one_and_update(doc! {"_id":&account.account_id}, update)
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await
            .map_err(storage_error("credential.link"))?
            .ok_or(Error::Unauthorized)?;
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
    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn retirement_preserves_admins_and_backups_and_releases_installed_actions() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let users = repo.db.collection::<Document>("users");
        let backups = repo.db.collection::<Document>("rustShellBackups");
        let actions = repo.db.collection::<Document>("userActions");
        let packages = repo.db.collection::<Document>("packages");
        users
            .insert_one(
                doc! {"_id":"old","loginCredentials":[{"id":"cred"}],"nonloginCredentials":[]},
            )
            .await
            .unwrap();
        actions
            .insert_many([
                doc! {"userId":"old","packageId":"pkg"},
                doc! {"userId":"other","packageId":"pkg"},
            ])
            .await
            .unwrap();
        packages
            .insert_one(doc! {"_id":"pkg","status":"ready"})
            .await
            .unwrap();
        let mut tx = repo.db.client().start_session().await.unwrap();
        for flags in [
            doc! {"isAdmin":true},
            doc! {"isAdmin":"invalid"},
            doc! {"suspended":{}},
        ] {
            users
                .update_one(doc! {"_id":"old"}, doc! {"$set":flags})
                .await
                .unwrap();
            tx.start_transaction().await.unwrap();
            assert!(matches!(
                repo.retire_unused_credential_account("cred", "new", &mut tx)
                    .await,
                Err(Error::Invalid(_))
            ));
            tx.abort_transaction().await.unwrap();
            users
                .update_one(
                    doc! {"_id":"old"},
                    doc! {"$unset":{"isAdmin":"","suspended":""}},
                )
                .await
                .unwrap();
        }
        backups.insert_one(doc! {"_id":"zip","accountId":"old","state":"ready","expires":DateTime::from_millis(DateTime::now().timestamp_millis()+60000)}).await.unwrap();
        tx.start_transaction().await.unwrap();
        assert!(matches!(
            repo.retire_unused_credential_account("cred", "new", &mut tx)
                .await,
            Err(Error::Invalid(_))
        ));
        tx.abort_transaction().await.unwrap();
        assert_eq!(actions.count_documents(doc! {}).await.unwrap(), 2);
        backups
            .update_one(doc! {"_id":"zip"}, doc! {"$set":{"state":"cleanup"}})
            .await
            .unwrap();
        tx.start_transaction().await.unwrap();
        assert!(matches!(
            repo.retire_unused_credential_account("cred", "new", &mut tx)
                .await,
            Err(Error::Invalid(_))
        ));
        tx.abort_transaction().await.unwrap();
        repo.db
            .collection::<Document>("settings")
            .insert_one(doc! {"_id":"preinstalledApps","value":[{"packageId":"pkg"}]})
            .await
            .unwrap();
        tx.start_transaction().await.unwrap();
        repo.retire_unused_credential_account("cred", "new", &mut tx)
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(users.find_one(doc! {"_id":"old"}).await.unwrap().is_none());
        assert_eq!(
            actions
                .count_documents(doc! {"userId":"old"})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            actions
                .count_documents(doc! {"userId":"other"})
                .await
                .unwrap(),
            1
        );
        assert!(packages
            .find_one(doc! {"_id":"pkg","shouldCleanup":true})
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn modern_demo_requires_a_durable_email_login_and_rolls_back_rejected_code() {
        use super::super::{email_delivery::CODE_FORMAT, hash};
        let (_dir, _mongo, repo) = super::super::test_replica::fixture_with_signup(true).await;
        let users = repo.db.collection::<Document>("users");
        let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 60000);
        let cookie = hash("fixture-login");
        let email = "demo@example.test";
        let code = |value: &str, login| {
            doc! {"algorithm":CODE_FORMAT,"digest":hash(value),"createdAt":DateTime::now(),
            "purpose":{"kind":"link","account":"demo","allowLogin":login}}
        };
        users.insert_many([
          doc! {"_id":"demo","type":"account","loginCredentials":[],"nonloginCredentials":[],"expires":expires,"services":{"resume":{"loginTokens":[{"hashedToken":"source","when":DateTime::now()}]}}},
          doc! {"_id":"email","type":"credential","profile":{},"services":{"email":{"email":email,"tokens":[code("one",false),code("two",true)]}}},
        ]).await.unwrap();
        repo.db
            .collection::<Document>("settings")
            .insert_one(doc! {"_id":"emailToken","value":true})
            .await
            .unwrap();
        repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&cookie),"accountId":"demo","loginHash":"source","expires":expires.timestamp_millis()}).await.unwrap();
        assert!(matches!(
            repo.verify_email_credential(&cookie, email, "one", false)
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(users
            .find_one(doc! {"_id":"demo","expires":expires,"loginCredentials":[]})
            .await
            .unwrap()
            .is_some());
        assert!(users
            .find_one(doc! {"_id":"email","services.email.tokens.digest":hash("one")})
            .await
            .unwrap()
            .is_some());
        let result = repo
            .verify_email_credential(&cookie, email, "two", true)
            .await
            .unwrap();
        assert!(result
            .credentials
            .iter()
            .any(|c| c.id == "email" && c.login));
        assert!(users
            .find_one(doc! {"_id":"demo","expires":{"$exists":false},"loginCredentials.id":"email"})
            .await
            .unwrap()
            .is_some());
    }
}
