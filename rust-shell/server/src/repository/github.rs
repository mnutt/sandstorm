//! Provider configuration and publication of server-verified GitHub identities.
use super::{
    error::storage_error,
    grain_policy::credential_in_organization,
    hash,
    presentation::{at, string, truth},
    Error, Repository,
};
use crate::{
    domain::{CredentialProfile, VerifiedCredential},
    github::{Config, Verified},
    read_model::AccountSettings,
};
use mongodb::{
    bson::{doc, serialize_to_bson, DateTime, Document},
    options::ReturnDocument,
    ClientSession,
};

impl Repository {
    pub async fn github_configuration(&self) -> Result<Config, Error> {
        if self
            .find("settings", doc! {"_id":"github","value":true})
            .await?
            .is_none()
        {
            return Err(Error::Invalid("GitHub sign-in is disabled."));
        }
        let config = self
            .find(
                "meteor_accounts_loginServiceConfiguration",
                doc! {"service":"github"},
            )
            .await?
            .ok_or(Error::Invalid("GitHub is not configured."))?;
        let client_id = string(&config, "clientId");
        let secret = string(&config, "secret");
        if client_id.is_empty() || secret.is_empty() {
            return Err(Error::Invalid("GitHub is not configured."));
        }
        Ok(Config { client_id, secret })
    }
    pub(super) async fn github_credential(
        &self,
        tx: &mut ClientSession,
        verified: &Verified,
    ) -> Result<Document, Error> {
        let settings = self.db.collection::<Document>("settings");
        if settings
            .update_one(
                doc! {"_id":"github","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("github.enabled"))?
            .matched_count
            == 0
        {
            return Err(Error::Invalid("GitHub sign-in is disabled."));
        }
        let identity = &verified.identity;
        if identity.id <= 0 || identity.login.is_empty() {
            return Err(Error::Unauthorized);
        }
        let email = identity
            .email
            .as_deref()
            .filter(|e| !e.is_empty())
            .or_else(|| {
                verified
                    .emails
                    .iter()
                    .find(|e| e.primary)
                    .map(|e| e.email.as_str())
            })
            .unwrap_or("");
        let service = doc! {"id":identity.id,"username":&identity.login,"name":&identity.name,"email":email,
        "avatar":&identity.avatar_url,"company":&identity.company,"blog":&identity.blog,"location":&identity.location,"bio":&identity.bio,
        "emails":serialize_to_bson(&verified.emails).map_err(|_|Error::Unavailable)?,"accessToken":&verified.access_token};
        let users = self.db.collection::<Document>("users");
        let mut credential = if let Some(existing) = users
            .find_one_and_update(
                doc! {"services.github.id":identity.id,"type":"credential"},
                doc! {"$set":{"services.github":&service},"$inc":{"rustShellWriteRevision":1}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await
            .map_err(storage_error("github.update"))?
        {
            existing
        } else {
            let row = doc! {"_id":hash(&format!("github:{}",identity.id)),"type":"credential","createdAt":DateTime::now(),"profile":{"name":&identity.name},"services":{"github":service}};
            let policy = settings
                .find_one_and_update(
                    doc! {"_id":"organizationSettings"},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("github.organization"))?;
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
                    .map_err(storage_error("github.membership"))?;
                if !membership
                    .as_ref()
                    .and_then(|m| m.get_document("value").ok())
                    .is_some_and(|m| credential_in_organization(m, &row))
                {
                    return Err(Error::Invalid("User not in organization."));
                }
            }
            users
                .insert_one(row.clone())
                .session(&mut *tx)
                .await
                .map_err(storage_error("github.create"))?;
            row
        };
        let id = string(&credential, "_id");
        let mut profile = credential
            .get_document("profile")
            .cloned()
            .unwrap_or_default();
        let handle = super::email_credentials::filter_handle(&identity.login);
        for (key, value) in [
            ("name", identity.login.as_str()),
            ("handle", handle.as_str()),
            ("pronoun", "neutral"),
            ("identicon", id.as_str()),
        ] {
            if profile.get_str(key).unwrap_or("").is_empty() {
                profile.insert(key, value);
            }
        }
        credential.insert("profile", profile);
        Ok(credential)
    }
    pub async fn link_github_credential(
        &self,
        token: &str,
        identity: &Verified,
    ) -> Result<AccountSettings, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            let credential = self.github_credential(tx, identity).await?;
            let profile = CredentialProfile {
                name: string(&credential, "profile.name"),
                handle: string(&credential, "profile.handle"),
                pronoun: string(&credential, "profile.pronoun"),
                identicon: string(&credential, "profile.identicon"),
                picture: at(&credential, "profile.picture")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
            };
            self.link_credential_in_transaction(
                account,
                &VerifiedCredential {
                    account_id: account.account_id.clone(),
                    id: string(&credential, "_id"),
                    allow_login: true,
                    profile,
                },
                tx,
            )
            .await
        };
        let result = result.await;
        write.finish(result).await
    }
}
