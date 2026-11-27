//! Native credential proof, account selection/creation, and session publication share a transaction.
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

enum LoginProof<'a> {
    Saml(&'a super::saml::SamlIdentity),
    Ldap(&'a super::ldap::Identity),
    OAuth(&'a crate::oauth::Verified),
    Email {
        email: &'a str,
        code: &'a str,
    },
    Development {
        name: &'a str,
        default_enabled: bool,
    },
}

pub struct LoginSession {
    pub token: String,
    pub refresh_quota: bool,
}
pub(super) fn secret() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
impl Repository {
    pub async fn login_with_saml(
        &self,
        identity: &super::saml::SamlIdentity,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        self.login_with_proof(LoginProof::Saml(identity), previous)
            .await
    }
    pub(super) async fn login_with_directory_identity(
        &self,
        identity: &super::ldap::Identity,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        self.login_with_proof(LoginProof::Ldap(identity), previous)
            .await
    }
    pub async fn login_with_oauth(
        &self,
        identity: &crate::oauth::Verified,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        self.login_with_proof(LoginProof::OAuth(identity), previous)
            .await
    }
    pub async fn login_with_email(
        &self,
        email: &str,
        code: &str,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        self.login_with_proof(
            LoginProof::Email {
                email,
                code: code.trim(),
            },
            previous,
        )
        .await
    }

    pub async fn login_with_dev_account(
        &self,
        name: &str,
        default_enabled: bool,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        self.login_with_proof(
            LoginProof::Development {
                name,
                default_enabled,
            },
            previous,
        )
        .await
    }

    async fn login_with_proof(
        &self,
        proof: LoginProof<'_>,
        previous: Option<&str>,
    ) -> Result<LoginSession, Error> {
        let token = secret()?;
        // Match Meteor's base64 SHA-256 resume-token representation. The secret
        // itself is never published: this login belongs only to the Rust shell.
        let login_hash = STANDARD.encode(Sha256::digest(secret()?.as_bytes()));
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("login.begin"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("login.begin"))?;
        let outcome = self
            .login_in_transaction(&mut tx, proof, previous, &token, &login_hash)
            .await;
        match outcome {
            Ok(refresh_quota) => {
                commit_once_more_if_unknown(&mut tx).await?;
                Ok(LoginSession {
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

    async fn login_in_transaction(
        &self,
        tx: &mut ClientSession,
        proof: LoginProof<'_>,
        previous: Option<&str>,
        token: &str,
        login_hash: &str,
    ) -> Result<bool, Error> {
        let settings = self.db.collection::<Document>("settings");
        let mut linked_session = Document::new();
        let mut provider_deadline = i64::MAX;
        if let LoginProof::Saml(identity) = &proof {
            provider_deadline = identity
                .session
                .deadline
                .map_or(i64::MAX, |d| d.timestamp_millis());
            linked_session.insert(
                "saml",
                mongodb::bson::serialize_to_document(&identity.session)
                    .map_err(|_| Error::Unavailable)?,
            );
        }
        let credential = match proof {
            LoginProof::Saml(identity) => self.saml_credential(tx, identity).await?,
            LoginProof::Ldap(identity) => self.ldap_credential(tx, identity).await?,
            LoginProof::OAuth(identity) => self.oauth_credential(tx, identity).await?,
            LoginProof::Email { email, code } => {
                self.email_login_credential(tx, email, code).await?
            }
            LoginProof::Development {
                name,
                default_enabled,
            } => self.dev_login_credential(tx, name, default_enabled).await?,
        };
        let now = DateTime::now();
        let users = self.db.collection::<Document>("users");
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
            .map_err(storage_error("login.organization"))?;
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
                .map_err(storage_error("login.membership"))?;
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
            .map_err(storage_error("login.account"))?
        {
            Some(account) => account,
            None => {
                if users
                    .find_one(doc! {"nonloginCredentials.id":&credential_id})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("login.nonlogin"))?
                    .is_some()
                {
                    return Err(Error::Invalid("This login method is linked to an account but is not allowed to sign in. Use another login method."));
                }
                if let LoginProof::Saml(identity) = proof {
                    if users
                        .find_one(
                            doc! {"type":"credential","services.saml.id":&identity.session.name_id},
                        )
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("saml.legacy"))?
                        .is_some()
                    {
                        return Err(Error::Invalid("Sign in to your existing account and link SAML in account settings to verify this identity."));
                    }
                }
                let id = ObjectId::new().to_hex();
                let dev = credential
                    .get_document("services")
                    .ok()
                    .and_then(|s| s.get_document("dev").ok());
                let dev_name = dev.map(|d| string(d, "name"));
                let fallback = dev_name
                    .as_ref()
                    .map(|n| n.split(' ').next().unwrap_or("").to_lowercase())
                    .unwrap_or_else(|| email_handle(&string(&credential, "services.email.email")));
                let name = dev_name.as_deref().unwrap_or(&fallback);
                let pronoun = if dev.is_some() {
                    match fallback.as_str() {
                        "alice" | "carol" => "female",
                        "bob" | "dave" => "male",
                        _ => "neutral",
                    }
                } else {
                    "neutral"
                };
                let mut profile = credential
                    .get_document("profile")
                    .cloned()
                    .unwrap_or_default();
                for (key, value) in [
                    ("name", name),
                    ("handle", fallback.as_str()),
                    ("pronoun", pronoun),
                    ("identicon", credential_id.as_str()),
                ] {
                    if profile.get_str(key).unwrap_or("").is_empty() {
                        profile.insert(key, value);
                    }
                }
                let mut account = doc! {"_id":&id,"type":"account","createdAt":now,"profile":profile,"loginCredentials":[{"id":&credential_id}],"nonloginCredentials":[]};
                if let Some(dev) = dev {
                    account.insert("signupKey", "devAccounts");
                    if truth(dev.get("isAdmin")) {
                        account.insert("isAdmin", true);
                    }
                    if truth(dev.get("hasCompletedSignup")) {
                        account.insert("hasCompletedSignup", true);
                    }
                }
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
                    .map_err(storage_error("login.create_account"))?;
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
            .min(provider_deadline)
            .min(millis(at(&account, "expires")).unwrap_or(i64::MAX));
        if expires <= now.timestamp_millis() {
            return Err(Error::Invalid("This account has expired."));
        }
        let id = string(&account, "_id");
        users.update_one(doc!{"_id":&id},doc!{"$push":{"services.resume.loginTokens":{"hashedToken":login_hash,"when":now}},"$inc":{"rustShellWriteRevision":1}}).session(&mut *tx).await.map_err(storage_error("login.resume"))?;
        let sessions = self.db.collection::<Document>("rustShellLinkedSessions");
        sessions
            .delete_many(doc! {"expires":{"$lte":now.timestamp_millis()}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.expired_sessions"))?;
        if let Some(previous) = previous {
            sessions
                .delete_one(doc! {"_id":hash(previous)})
                .session(&mut *tx)
                .await
                .map_err(storage_error("login.replace"))?;
        }
        linked_session.extend(
            doc! {"_id":hash(token),"accountId":id,"loginHash":login_hash,"expires":expires},
        );
        sessions
            .insert_one(linked_session)
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.publish"))?;
        let quota = settings
            .find_one(doc! {"_id":"quotaLdapAttribute"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.quota"))?;
        Ok(quota.as_ref().is_some_and(|q| truth(q.get("value")))
            && !truth(account.get("isAdmin"))
            && (self.referrals_enabled
                || truth(self.policy_setting(tx, "quotaEnabled").await?.as_ref()))
            && truth(self.policy_setting(tx, "quotaLdapEnabled").await?.as_ref()))
    }

    async fn email_login_credential(
        &self,
        tx: &mut ClientSession,
        email: &str,
        code: &str,
    ) -> Result<Document, Error> {
        let settings = self.db.collection::<Document>("settings");
        if settings
            .update_one(
                doc! {"_id":"emailToken","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.enabled"))?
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
            .return_document(ReturnDocument::After).session(&mut *tx).await.map_err(storage_error("login.consume"))?.ok_or(Error::InvalidEmailCode)?;
        Ok(credential)
    }

    async fn dev_login_credential(
        &self,
        tx: &mut ClientSession,
        name: &str,
        default_enabled: bool,
    ) -> Result<Document, Error> {
        let (display_name, is_admin) = match name {
            "Alice" => ("Alice Dev Admin", true),
            "Bob" => ("Bob Dev User", false),
            "Carol" => ("Carol Dev User", false),
            "Dave" => ("Dave Dev User", false),
            _ => return Err(Error::Invalid("Choose a listed development account.")),
        };
        let setting = self
            .db
            .collection::<Document>("settings")
            .find_one_and_update(
                doc! {"_id":"devAccounts"},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.dev_enabled"))?;
        if !setting
            .as_ref()
            .map(|s| s.get_bool("value").unwrap_or(false))
            .unwrap_or(default_enabled)
        {
            return Err(Error::Invalid("Development accounts are disabled."));
        }
        let users = self.db.collection::<Document>("users");
        if let Some(credential) = users
            .find_one_and_update(
                doc! {"services.dev.name":display_name},
                doc! {"$inc":{"rustShellWriteRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.dev_credential"))?
        {
            if credential.get_str("type").ok() != Some("credential") {
                return Err(Error::Unauthorized);
            }
            return Ok(credential);
        }
        let credential = doc! {"_id":hash(&format!("dev:{display_name}")),"type":"credential","createdAt":DateTime::now(),
        "profile":{"name":display_name},"services":{"dev":{"name":display_name,"isAdmin":is_admin,"hasCompletedSignup":false}}};
        users
            .insert_one(credential.clone())
            .session(&mut *tx)
            .await
            .map_err(storage_error("login.create_dev_credential"))?;
        Ok(credential)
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
            .map_err(storage_error("login.preinstalled"))?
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
                .map_err(storage_error("login.preinstall_package"))?;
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
                    .map_err(storage_error("login.preinstall_actions"))?;
            }
        }
        Ok(())
    }
}
