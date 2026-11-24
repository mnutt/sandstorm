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

fn credential_ids(user: &Document, field: &str) -> Vec<String> {
    user.get_array(field)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_document()?.get_str("id").ok().map(str::to_owned))
        .collect()
}
fn verified_emails(credential: &Document, ldap_field: &str) -> Vec<String> {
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
    } else if at(credential, "services.oidc").is_some() {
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
impl Repository {
    pub(super) async fn account_settings_projection(
        &self,
        user: &Document,
        tx: &mut ClientSession,
    ) -> Result<AccountSettings, Error> {
        let settings = self.db.collection::<Document>("settings");
        let mut cursor = settings.find(doc! {"_id":{"$in":["emailToken","github","google","oidc","saml","ldapEmailField"]}})
            .session(&mut *tx).await.map_err(storage_error("account.settings"))?;
        let mut values = Document::new();
        while let Some(setting) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("account.settings"))?
        {
            if let (Ok(key), Some(value)) = (setting.get_str("_id"), setting.get("value")) {
                values.insert(key, value.clone());
            }
        }
        let enabled = |key| values.get_bool(key).unwrap_or(false);
        let mut result = AccountSettings {
            email_enabled: enabled("emailToken"),
            github_enabled: enabled("github"),
            google_enabled: enabled("google"),
            oidc_enabled: enabled("oidc"),
            saml_enabled: enabled("saml"),
            ..Default::default()
        };
        let login = credential_ids(user, "loginCredentials");
        let mut ids = login.clone();
        ids.extend(credential_ids(user, "nonloginCredentials"));
        let mut cursor = self
            .db
            .collection::<Document>("users")
            .find(doc! {"_id":{"$in":&ids}})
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
        let mut unverified = Vec::new();
        for id in ids {
            let Some(credential) = credentials.remove(&id) else {
                continue;
            };
            for email in verified_emails(
                &credential,
                values.get_str("ldapEmailField").unwrap_or("mail"),
            ) {
                if !result.emails.iter().any(|row| row.email == email) {
                    result.emails.push(AccountEmail {
                        primary: email == string(user, "primaryEmail"),
                        email,
                        verified: true,
                    });
                }
            }
            let email = string(&credential, "unverifiedEmail");
            if !email.is_empty() {
                unverified.push(email);
            }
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
        for email in unverified {
            if !result.emails.iter().any(|row| row.email == email) {
                result.emails.push(AccountEmail {
                    email,
                    verified: false,
                    primary: false,
                });
            }
        }
        if !result.emails.iter().any(|row| row.primary) {
            if let Some(first) = result.emails.first_mut() {
                first.primary = true;
            }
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
            if is_login
                && change != CredentialChange::SetLoginAllowed(true)
                && !login.iter().any(|value| value != id)
            {
                return Err(Error::Invalid("Keep at least one login method."));
            }
            let users = self.db.collection::<Document>("users");
            // Native changes to a credential serialize across accounts as well as
            // against primary-email selection. The account write below protects
            // the last-login check even across distinct linked sessions.
            let guarded = users
                .update_one(doc! {"_id":id}, doc! {"$inc":{"rustShellWriteRevision":1}})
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
            (
                doc! {"services":{"oidc":{"email":"a@test"}}},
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
