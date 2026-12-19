//! Account display and verified primary-email selection share the same projection.
use super::{
    error::storage_error,
    presentation::{at, string},
    Error, Repository,
};
use crate::read_model::{AccountCredential, AccountEmail, AccountSettings};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};

pub(super) fn credential_ids(user: &Document, field: &str) -> Vec<String> {
    user.get_array(field)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_document()?.get_str("id").ok().map(str::to_owned))
        .collect()
}
pub(super) fn verified_emails(credential: &Document, ldap_field: &str) -> Vec<String> {
    let one = |path| {
        at(credential, path)
            .and_then(Bson::as_str)
            .filter(|email| !email.is_empty())
            .map(str::to_owned)
            .into_iter()
            .collect()
    };
    if at(credential, "services.google.verified_email") == Some(&Bson::Boolean(true)) {
        one("services.google.email")
    } else if at(credential, "services.oidc.email_verified") == Some(&Bson::Boolean(true)) {
        one("services.oidc.email")
    } else if at(credential, "services.email").is_some() {
        one("services.email.email")
    } else if let Some(Bson::Array(emails)) = at(credential, "services.github.emails") {
        emails
            .iter()
            .filter_map(|email| {
                let email = email.as_document()?;
                (email.get_bool("verified").ok() == Some(true))
                    .then(|| email.get_str("email").ok())
                    .flatten()
                    .filter(|email| !email.is_empty())
                    .map(str::to_owned)
            })
            .collect()
    } else if let Some(Bson::Document(attrs)) = at(credential, "services.ldap.rawAttrs") {
        attrs
            .get_str(ldap_field)
            .ok()
            .filter(|email| !email.is_empty())
            .map(str::to_owned)
            .into_iter()
            .collect()
    } else {
        one("services.saml.email")
    }
}
pub(super) fn account_emails(
    credentials: &[Document],
    primary: &str,
    ldap_field: &str,
) -> Vec<AccountEmail> {
    let mut emails: Vec<AccountEmail> = Vec::new();
    let mut unverified = Vec::new();
    for credential in credentials {
        for email in verified_emails(credential, ldap_field) {
            if !emails.iter().any(|row| row.email == email) {
                emails.push(AccountEmail {
                    primary: email == primary,
                    email,
                    verified: true,
                });
            }
        }
        let email = string(credential, "unverifiedEmail");
        if !email.is_empty() {
            unverified.push(email);
        }
    }
    for email in unverified {
        if !emails.iter().any(|row| row.email == email) {
            emails.push(AccountEmail {
                email,
                verified: false,
                primary: false,
            });
        }
    }
    if !emails.iter().any(|row| row.primary) {
        if let Some(first) = emails.first_mut() {
            first.primary = true;
        }
    }
    emails
}
pub(super) fn organization_member(
    membership: Option<&Bson>,
    login: &[String],
    credentials: &[Document],
) -> bool {
    membership.and_then(Bson::as_document).is_some_and(|rules| {
        credentials.iter().any(|credential| {
            login.contains(&string(credential, "_id"))
                && super::grain_policy::credential_in_organization(rules, credential)
        })
    })
}

impl Repository {
    pub(super) async fn ordered_credentials(
        &self,
        user: &Document,
        tx: &mut ClientSession,
    ) -> Result<Vec<Document>, Error> {
        self.ordered_credentials_projection(user, tx, None).await
    }
    pub(super) async fn ordered_credentials_projection(
        &self,
        user: &Document,
        tx: &mut ClientSession,
        fields: Option<Document>,
    ) -> Result<Vec<Document>, Error> {
        let mut ids = credential_ids(user, "loginCredentials");
        ids.extend(credential_ids(user, "nonloginCredentials"));
        let users = self.db.collection::<Document>("users");
        let query = users.find(doc! {"_id":{"$in":&ids}});
        let query = if let Some(fields) = fields {
            query.projection(fields)
        } else {
            query
        };
        let mut cursor = query
            .session(&mut *tx)
            .await
            .map_err(storage_error("account.credentials"))?;
        let mut credentials = std::collections::HashMap::new();
        while let Some(credential) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("account.credentials"))?
        {
            credentials.insert(string(&credential, "_id"), credential);
        }
        Ok(ids.iter().filter_map(|id| credentials.remove(id)).collect())
    }
    pub(super) async fn account_settings_projection(
        &self,
        user: &Document,
        tx: &mut ClientSession,
    ) -> Result<AccountSettings, Error> {
        let settings = self.authentication_settings(tx, false).await?;
        let options = &settings.options;
        let mut result = AccountSettings {
            can_invite: user.get_bool("isAdmin").unwrap_or(false),
            email_enabled: options.email,
            github_enabled: options.github,
            google_enabled: options.google,
            oidc_enabled: options.oidc,
            saml_enabled: options.saml,
            ldap_enabled: options.ldap,
            ..Default::default()
        };
        let login = credential_ids(user, "loginCredentials");
        let credentials = self.ordered_credentials(user, tx).await?;
        let membership = self.policy_setting(tx, "organizationMembership").await?;
        result.can_delete_own_account =
            !organization_member(membership.as_ref(), &login, &credentials);
        result.emails = account_emails(
            &credentials,
            &string(user, "primaryEmail"),
            &settings.ldap_email_field,
        );
        for credential in credentials {
            let id = string(&credential, "_id");
            let services = credential
                .get_document("services")
                .map_err(|_| Error::Invalid("Credential service is unavailable."))?;
            let mut names = services.keys().filter(|name| name.as_str() != "resume");
            let service = names
                .next()
                .filter(|_| names.next().is_none())
                .ok_or(Error::Invalid("Credential service is unavailable."))?;
            let field = match service.as_str() {
                "github" | "ldap" => "username",
                "google" | "email" => "email",
                "oidc" | "saml" => "id",
                "dev" => "name",
                "demo" => "",
                _ => return Err(Error::Invalid("Credential service is unavailable.")),
            };
            result.credentials.push(AccountCredential {
                name: if service == "demo" {
                    id.clone()
                } else {
                    string(&credential, &format!("services.{service}.{field}"))
                },
                picture_url: self.picture(&credential),
                login: login.contains(&id),
                id,
                service: service.clone(),
            });
        }
        Ok(result)
    }
    pub async fn account_settings(&self, token: &str) -> Result<AccountSettings, Error> {
        let account = self.authorize(token).await?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("account.read"))?;
        let result = self
            .account_settings_projection(&account.user, &mut tx)
            .await?;
        self.authorize(token).await?;
        Ok(result)
    }
    pub async fn change_credential(
        &self,
        token: &str,
        id: &str,
        change: crate::domain::CredentialChange,
    ) -> Result<AccountSettings, Error> {
        use crate::domain::CredentialChange;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let login = credential_ids(&account.user, "loginCredentials");
            let nonlogin = credential_ids(&account.user, "nonloginCredentials");
            let is_login = login.iter().any(|value| value == id);
            if id.is_empty() || (!is_login && !nonlogin.iter().any(|value| value == id)) {
                return Err(Error::CredentialNotOwned);
            }
            let users = self.db.collection::<Document>("users");
            if is_login && change != CredentialChange::SetLoginAllowed(true) {
                let alternatives: Vec<_> = login.iter().map(String::as_str).filter(|other| *other != id).collect();
                let usable = !alternatives.is_empty() && users.find_one(doc! {
                    "_id":{"$in":alternatives}, "type":{"$ne":"account"}, "loginCredentials":{"$exists":false},
                    "suspended":{"$exists":false}, "expires":{"$exists":false}, "services.demo":{"$exists":false},
                }).projection(doc! {"_id":1}).session(&mut *tx).await.map_err(storage_error("account.remaining_login"))?.is_some();
                if !usable { return Err(Error::Invalid("Keep at least one login method.")); }
            }
            // Native changes to a credential serialize across accounts as well as
            // against primary-email selection. The account write below protects
            // the last-login check even across distinct linked sessions.
            let mut guard = doc! {"_id":id, "loginCredentials":{"$exists":false}, "type":{"$ne":"account"}};
            if change == CredentialChange::SetLoginAllowed(true) {
                guard.extend(doc! {"suspended":{"$exists":false},"expires":{"$exists":false},"services.demo":{"$exists":false}});
            }
            let guarded = users
                .update_one(guard, doc! {"$inc":{"rustShellWriteRevision":1}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("account.credential_guard"))?;
            if change == CredentialChange::SetLoginAllowed(true) && guarded.matched_count == 0 {
                return Err(Error::Invalid("Credential is no longer available."));
            }
            if change == CredentialChange::SetLoginAllowed(true)
                && users
                    .find_one(doc! {"_id":{"$ne":&account.account_id},"$or":[
                        {"loginCredentials.id":id},{"nonloginCredentials.id":id}
                    ]})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("account.credential_shared"))?
                    .is_some()
            {
                return Err(Error::Invalid(
                    "A credential shared with another account cannot be used to log in.",
                ));
            }
            let modifier = match change {
                CredentialChange::Unlink => Some(
                    doc! {"$pull":{"loginCredentials":{"id":id},"nonloginCredentials":{"id":id}}},
                ),
                CredentialChange::SetLoginAllowed(allowed) if allowed != is_login => {
                    let (from, to) = if allowed {
                        ("nonloginCredentials", "loginCredentials")
                    } else {
                        ("loginCredentials", "nonloginCredentials")
                    };
                    Some(doc! {"$pull":{from:{"id":id}},"$addToSet":{to:{"id":id}}})
                }
                _ => None,
            };
            let user = if let Some(modifier) = modifier {
                users
                    .find_one_and_update(doc! {"_id":&account.account_id}, modifier)
                    .return_document(mongodb::options::ReturnDocument::After)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("account.change_credential"))?
                    .ok_or(Error::Unauthorized)?
            } else {
                account.user.clone()
            };
            self.account_settings_projection(&user, tx).await
        }
        .await;
        write.finish(outcome).await
    }
    pub async fn set_primary_email(
        &self,
        token: &str,
        email: &str,
    ) -> Result<AccountSettings, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            // Serialize verified-address selection against credential edits as well
            // as account unlinking. Never commit authority read from a stale credential.
            let mut ids = credential_ids(&account.user, "loginCredentials");
            ids.extend(credential_ids(&account.user, "nonloginCredentials"));
            self.db
                .collection::<Document>("users")
                .update_many(
                    doc! {"_id":{"$in":ids}},
                    doc! {"$inc":{"rustShellWriteRevision":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("account.primary_credentials"))?;
            let mut result = self.account_settings_projection(&account.user, tx).await?;
            if !result
                .emails
                .iter()
                .any(|row| row.email == email && row.verified)
            {
                return Err(Error::Invalid(
                    "Choose a verified email address belonging to your account.",
                ));
            }
            self.db
                .collection::<Document>("users")
                .update_one(
                    doc! {"_id":&account.account_id},
                    doc! {"$set":{"primaryEmail":email}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("account.primary_email"))?;
            for row in &mut result.emails {
                row.primary = row.email == email;
            }
            Ok(result)
        }
        .await;
        write.finish(outcome).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_verification_rules_match_existing_accounts() {
        for (credential, expected) in [
            (
                doc! {"services":{"google":{"email":"a@test","verified_email":true}}},
                vec!["a@test"],
            ),
            (
                doc! {"services":{"google":{"email":"a@test","verified_email":false}}},
                vec![],
            ),
            (doc! {"services":{"oidc":{"email":"a@test"}}}, vec![]),
            (
                doc! {"services":{"oidc":{"email":"a@test","email_verified":false}}},
                vec![],
            ),
            (
                doc! {"services":{"oidc":{"email":"a@test","email_verified":true}}},
                vec!["a@test"],
            ),
            (
                doc! {"services":{"saml":{"email":"a@test"}}},
                vec!["a@test"],
            ),
            (
                doc! {"services":{"ldap":{"rawAttrs":{"custom.mail":"a@test","mail":"wrong@test"}}}},
                vec!["a@test"],
            ),
            (
                doc! {"services":{"github":{"emails":[{"email":"a@test","verified":true},{"email":"b@test","verified":false}]}}},
                vec!["a@test"],
            ),
            (
                doc! {"unverifiedEmail":"a@test","services":{"dev":{"name":"Alice"}}},
                vec![],
            ),
        ] {
            assert_eq!(verified_emails(&credential, "custom.mail"), expected);
        }
    }
}

#[cfg(test)]
mod rpc_tests;
