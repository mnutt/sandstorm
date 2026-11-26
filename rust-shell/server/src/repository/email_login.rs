//! Email proof, account selection/creation, and session publication are one transaction.
use super::{
    email_credentials::email_handle,
    error::storage_error,
    grain_policy::credential_in_organization,
    hash,
    presentation::{at, millis, string, truth},
    writes::commit_once_more_if_unknown,
    Error, Repository,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::{
    bson::{doc, oid::ObjectId, DateTime, Document},
    options::ReturnDocument,
    ClientSession,
};
use sha2::{Digest, Sha256};

pub struct EmailLogin {
    pub token: String,
    pub refresh_quota: bool,
}
fn secret() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
impl Repository {
    pub async fn login_with_email(
        &self,
        email: &str,
        code: &str,
        previous: Option<&str>,
    ) -> Result<EmailLogin, Error> {
        let token = secret()?;
        // Match Meteor's base64 SHA-256 resume-token representation. The secret
        // itself is never published: this login belongs only to the Rust shell.
        let login_hash = STANDARD.encode(Sha256::digest(secret()?.as_bytes()));
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("email_login.begin"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("email_login.begin"))?;
        let outcome = self
            .email_login_in_transaction(&mut tx, email, code.trim(), previous, &token, &login_hash)
            .await;
        match outcome {
            Ok(refresh_quota) => {
                commit_once_more_if_unknown(&mut tx).await?;
                Ok(EmailLogin {
                    token,
                    refresh_quota,
                })
            }
            Err(error) => {
                let _ = tx.abort_transaction().await;
                Err(error)
            }
        }
    }

    async fn email_login_in_transaction(
        &self,
        tx: &mut ClientSession,
        email: &str,
        code: &str,
        previous: Option<&str>,
        token: &str,
        login_hash: &str,
    ) -> Result<bool, Error> {
        let settings = self.db.collection::<Document>("settings");
        if settings
            .update_one(
                doc! {"_id":"emailToken","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.enabled"))?
            .matched_count
            == 0
        {
            return Err(Error::Invalid("Email login is disabled."));
        }
        if email.is_empty() || code.is_empty() {
            return Err(Error::InvalidEmailCode);
        }
        let now = DateTime::now();
        let users = self.db.collection::<Document>("users");
        let credential = users.find_one_and_update(doc!{
            "type":"credential", "services.email.email":email,
            "services.email.tokens":{"$elemMatch":{"algorithm":"sha-256","digest":hash(code),"createdAt":{"$gt":DateTime::from_millis(now.timestamp_millis()-3600000)}}},
        }, doc!{"$pull":{"services.email.tokens":{"algorithm":"sha-256","digest":hash(code)}}})
            .return_document(ReturnDocument::After).session(&mut *tx).await.map_err(storage_error("email_login.consume"))?.ok_or(Error::InvalidEmailCode)?;
        if truth(at(&credential, "suspended.admin")) {
            return Err(Error::Invalid(
                "This user has been suspended. Contact the server administrator.",
            ));
        }
        let policy = settings
            .find_one_and_update(
                doc! {"_id":"organizationSettings"},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.organization"))?;
        if policy
            .as_ref()
            .is_some_and(|p| truth(at(p, "value.disallowGuests")))
        {
            let membership = settings
                .find_one_and_update(
                    doc! {"_id":"organizationMembership"},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("email_login.membership"))?;
            // Credential login itself must pass this policy before account login.
            if !membership
                .as_ref()
                .and_then(|m| m.get_document("value").ok())
                .is_some_and(|m| credential_in_organization(m, &credential))
            {
                return Err(Error::Invalid("User not in organization."));
            }
        }
        let credential_id = string(&credential, "_id");
        let account = match users
            .find_one(doc! {"loginCredentials.id":&credential_id})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.account"))?
        {
            Some(account) => account,
            None => {
                if users
                    .find_one(doc! {"nonloginCredentials.id":&credential_id})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("email_login.nonlogin"))?
                    .is_some()
                {
                    return Err(Error::Invalid("This email is linked to an account but is not allowed to sign in. Use another login method."));
                }
                let id = ObjectId::new().to_hex();
                let fallback = email_handle(email);
                let mut profile = credential
                    .get_document("profile")
                    .cloned()
                    .unwrap_or_default();
                for (key, value) in [
                    ("name", fallback.as_str()),
                    ("handle", fallback.as_str()),
                    ("pronoun", "neutral"),
                    ("identicon", credential_id.as_str()),
                ] {
                    if profile.get_str(key).unwrap_or("").is_empty() {
                        profile.insert(key, value);
                    }
                }
                let mut account = doc! {"_id":&id,"type":"account","createdAt":now,"profile":profile,"loginCredentials":[{"id":&credential_id}],"nonloginCredentials":[]};
                if self.referrals_enabled {
                    let mut random = [0u8; 8];
                    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
                    account.insert(
                        "experiments",
                        if u64::from_le_bytes(random) < u64::MAX / 10 {
                            doc! {"freeGrainLimit":100}
                        } else {
                            doc! {"freeGrainLimit":"control"}
                        },
                    );
                }
                users
                    .insert_one(account.clone())
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("email_login.create_account"))?;
                self.preinstall_account_apps(tx, &id).await?;
                account
            }
        };
        if account.contains_key("suspended") {
            return Err(Error::Invalid(
                "This account has been suspended. Contact the server administrator.",
            ));
        }
        let expires = (now.timestamp_millis() + 12 * 60 * 60 * 1000)
            .min(millis(at(&account, "expires")).unwrap_or(i64::MAX));
        if expires <= now.timestamp_millis() {
            return Err(Error::Invalid("This account has expired."));
        }
        let id = string(&account, "_id");
        users.update_one(doc!{"_id":&id},doc!{"$push":{"services.resume.loginTokens":{"hashedToken":login_hash,"when":now}},"$inc":{"rustShellWriteRevision":1}}).session(&mut *tx).await.map_err(storage_error("email_login.resume"))?;
        let sessions = self.db.collection::<Document>("rustShellLinkedSessions");
        sessions
            .delete_many(doc! {"expires":{"$lte":now.timestamp_millis()}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.expired_sessions"))?;
        if let Some(previous) = previous {
            sessions
                .delete_one(doc! {"_id":hash(previous)})
                .session(&mut *tx)
                .await
                .map_err(storage_error("email_login.replace"))?;
        }
        sessions
            .insert_one(
                doc! {"_id":hash(token),"accountId":id,"loginHash":login_hash,"expires":expires},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.publish"))?;
        let quota = settings
            .find_one(doc! {"_id":"quotaLdapAttribute"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.quota"))?;
        Ok(quota.as_ref().is_some_and(|q| truth(q.get("value"))))
    }

    async fn preinstall_account_apps(
        &self,
        tx: &mut ClientSession,
        account: &str,
    ) -> Result<(), Error> {
        let settings = self
            .db
            .collection::<Document>("settings")
            .find_one(doc! {"_id":"preinstalledApps"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email_login.preinstalled"))?
            .unwrap_or_default();
        for app in settings
            .get_array("value")
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_document())
            .filter(|a| string(a, "status") == "ready")
        {
            let id = string(app, "packageId");
            let package = self
                .db
                .collection::<Document>("packages")
                .find_one_and_update(
                    doc! {"_id":&id,"status":"ready"},
                    doc! {"$inc":{"rustShellInstallRevision":1},"$unset":{"shouldCleanup":""}},
                )
                .return_document(ReturnDocument::After)
                .session(&mut *tx)
                .await
                .map_err(storage_error("email_login.preinstall_package"))?;
            let Some(package) = package else {
                continue;
            };
            let Ok(rows) =
                super::installation_confirmation::action_documents(account, &id, &package)
            else {
                // An invalid preinstall must not prevent account creation.
                continue;
            };
            if !rows.is_empty() {
                self.db
                    .collection::<Document>("userActions")
                    .insert_many(rows)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("email_login.preinstall_actions"))?;
            }
        }
        Ok(())
    }
}
