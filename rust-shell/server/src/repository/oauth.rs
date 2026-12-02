//! Native OAuth configuration and transactional credential publication.
use super::{
    error::storage_error,
    grain_policy::credential_in_organization,
    hash,
    presentation::{at, string, truth},
    Error, Repository,
};
use crate::{
    domain::{CredentialProfile, VerifiedCredential},
    oauth::{Config, Provider, Verified},
    read_model::AccountSettings,
};
use mongodb::{
    bson::{doc, DateTime, Document},
    options::ReturnDocument,
    ClientSession,
};
#[derive(Clone, Copy)]
pub enum ProviderIdentity<'a> {
    Ldap(&'a super::ldap::Identity),
    OAuth(&'a Verified),
    Saml(&'a super::saml_flow::ConfirmedSaml),
}

impl Repository {
    pub async fn oauth_configuration(&self, provider: Provider) -> Result<Config, Error> {
        if self
            .find("settings", doc! {"_id":provider.name(),"value":true})
            .await?
            .is_none()
        {
            return Err(Error::Invalid("OAuth provider sign-in is disabled."));
        }
        let config = self
            .find(
                "meteor_accounts_loginServiceConfiguration",
                doc! {"service":provider.name()},
            )
            .await?
            .ok_or(Error::Invalid("OAuth provider is not configured."))?;
        Self::parse_oauth_configuration(provider, &config)
    }

    fn parse_oauth_configuration(provider: Provider, config: &Document) -> Result<Config, Error> {
        let client_id = string(config, "clientId");
        let secret = string(config, "secret");
        let oidc = if provider == Provider::Oidc {
            let invalid = || Error::Invalid("OpenID Connect is not configured correctly.");
            let metadata = serde_json::from_value(
                serde_json::to_value(config.get_document("issuer").map_err(|_| invalid())?)
                    .map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let authentication = match config
                .get_str("clientAuthMethod")
                .unwrap_or("client_secret_basic")
            {
                "client_secret_basic" => crate::oidc::ClientAuthentication::Basic,
                "client_secret_post" => crate::oidc::ClientAuthentication::Post,
                "none" => crate::oidc::ClientAuthentication::None,
                _ => return Err(invalid()),
            };
            let mut scopes = match config.get("requestPermissions") {
                Some(mongodb::bson::Bson::Array(values)) => values
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned).ok_or_else(invalid))
                    .collect::<Result<Vec<_>, _>>()?,
                None => vec!["openid".into(), "profile".into(), "email".into()],
                _ => return Err(invalid()),
            };
            if !scopes.iter().any(|scope| scope == "openid") {
                scopes.insert(0, "openid".into());
            }
            let oidc = crate::oidc::Configuration {
                metadata,
                authentication,
                scopes,
            };
            oidc.validate().map_err(|_| invalid())?;
            Some(oidc)
        } else {
            None
        };
        if client_id.is_empty()
            || (secret.is_empty()
                && !oidc
                    .as_ref()
                    .is_some_and(|o| o.authentication == crate::oidc::ClientAuthentication::None))
        {
            return Err(Error::Invalid("OAuth provider is not configured."));
        }
        let parameters = if provider == Provider::Google {
            config
                .get_document("loginUrlParameters")
                .ok()
                .map(|parameters| {
                    parameters
                        .iter()
                        .filter(|(key, _)| {
                            matches!(
                                key.as_str(),
                                "access_type"
                                    | "prompt"
                                    | "login_hint"
                                    | "hd"
                                    | "include_granted_scopes"
                                    | "hl"
                                    | "approval_prompt"
                            )
                        })
                        .filter_map(|(key, value)| match value {
                            mongodb::bson::Bson::String(v) => Some((key.clone(), v.clone())),
                            mongodb::bson::Bson::Boolean(v) => Some((key.clone(), v.to_string())),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Default::default()
        };
        Ok(Config {
            client_id,
            secret,
            parameters,
            oidc,
        })
    }
    pub(super) async fn oauth_credential(
        &self,
        tx: &mut ClientSession,
        identity: &Verified,
    ) -> Result<Document, Error> {
        let (provider, expected) = match identity {
            Verified::Github(v) => (Provider::Github, v.config),
            Verified::Google(v) => (Provider::Google, v.config),
            Verified::Oidc(v) => (Provider::Oidc, v.config),
        };
        self.guard_oauth_config(tx, provider, expected).await?;
        match identity {
            Verified::Github(identity) => self.github_credential(tx, identity).await,
            Verified::Google(identity) => self.google_credential(tx, identity).await,
            Verified::Oidc(identity) => self.oidc_credential(tx, identity).await,
        }
    }
    pub(super) async fn guard_oauth_config(
        &self,
        tx: &mut ClientSession,
        provider: Provider,
        expected: [u8; 32],
    ) -> Result<(), Error> {
        // Serialize publication with both native and Meteor configuration edits.
        let config = self
            .db
            .collection::<Document>("meteor_accounts_loginServiceConfiguration")
            .find_one_and_update(
                doc! {"service":provider.name()},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("oauth.config_guard"))?
            .ok_or(Error::Invalid(
                "Provider configuration changed. Start again.",
            ))?;
        if Self::parse_oauth_configuration(provider, &config)?.fingerprint() != expected {
            return Err(Error::Invalid(
                "Provider configuration changed. Start again.",
            ));
        }
        Ok(())
    }
    pub(super) async fn guard_provider_enabled(
        &self,
        tx: &mut ClientSession,
        provider: &str,
    ) -> Result<(), Error> {
        let settings = self.db.collection::<Document>("settings");
        if settings
            .update_one(
                doc! {"_id":provider,"value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("oauth.enabled"))?
            .matched_count
            == 0
        {
            return Err(Error::Invalid("Provider sign-in is disabled."));
        }
        Ok(())
    }
    pub(super) async fn publish_provider_credential(
        &self,
        tx: &mut ClientSession,
        provider: &'static str,
        service: Document,
        defaults: (&str, &str, &str),
        id: &str,
    ) -> Result<Document, Error> {
        let (name, handle, pronoun) = defaults;
        let settings = self.db.collection::<Document>("settings");
        self.guard_provider_enabled(tx, provider).await?;
        let updates: Document = service
            .iter()
            .map(|(key, value)| (format!("services.{}.{key}", provider), value.clone()))
            .collect();
        let users = self.db.collection::<Document>("users");
        let mut credential = if let Some(existing) = users
            .find_one_and_update(
                doc! {(format!("services.{}.id", provider)):service.get("id").cloned().ok_or(Error::Unauthorized)?,"type":"credential"},
                doc! {"$set":updates,"$inc":{"rustShellWriteRevision":1}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await
            .map_err(storage_error("oauth.update"))?
        {
            existing
        } else {
            let row = doc! {"_id":hash(&format!("{}:{}",provider, id)),"type":"credential","createdAt":DateTime::now(),"profile":{"name":name},"services":{(provider):service}};
            let policy = settings
                .find_one_and_update(
                    doc! {"_id":"organizationSettings"},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("oauth.organization"))?;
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
                    .map_err(storage_error("oauth.membership"))?;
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
                .map_err(storage_error("oauth.create"))?;
            row
        };
        let id = string(&credential, "_id");
        let mut profile = credential
            .get_document("profile")
            .cloned()
            .unwrap_or_default();
        for (key, value) in [
            ("name", name),
            ("handle", handle),
            ("pronoun", pronoun),
            ("identicon", id.as_str()),
        ] {
            if profile.get_str(key).unwrap_or("").is_empty() {
                profile.insert(key, value);
            }
        }
        credential.insert("profile", profile);
        Ok(credential)
    }
    pub async fn link_provider_credential(
        &self,
        token: &str,
        identity: ProviderIdentity<'_>,
    ) -> Result<AccountSettings, Error> {
        super::writes::retry_aborted(|| self.link_provider_once(token, identity)).await
    }

    async fn link_provider_once(
        &self,
        token: &str,
        identity: ProviderIdentity<'_>,
    ) -> Result<AccountSettings, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            let credential = match identity {
                ProviderIdentity::Ldap(identity) => self.ldap_credential(tx, identity).await?,
                ProviderIdentity::OAuth(identity) => self.oauth_credential(tx, identity).await?,
                ProviderIdentity::Saml(identity) => self.saml_credential(tx, identity).await?,
            };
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
