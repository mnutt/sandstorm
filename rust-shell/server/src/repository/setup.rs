//! A setup session can configure sign-in and promote the account confirmed in the same browser.
use super::{
    denied, error::storage_error, login, token_hash, writes::commit_once_more_if_unknown, Error,
    Repository,
};
use mongodb::bson::{doc, DateTime, Document};
use serde::Deserialize;

const SETUP_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;
fn active(token: &str) -> Document {
    let now = DateTime::now();
    doc! {"_id":"current-session","hashedSessionId":token_hash(token),"creationDate":{"$lte":now,"$gt":DateTime::from_millis(now.timestamp_millis()-SETUP_LIFETIME_MS)}}
}

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Provider {
    Github {
        client_id: String,
        secret: String,
    },
    Google {
        client_id: String,
        secret: String,
    },
    Oidc {
        client_id: String,
        secret: String,
        metadata: String,
    },
    Email {
        hostname: String,
        port: u16,
        username: String,
        password: String,
        sender: String,
        secure: Option<bool>,
        ca_pem: Option<String>,
    },
    Ldap {
        url: String,
        base: String,
        attribute: String,
        bind_dn: String,
        password: String,
        ca: String,
    },
    Saml {
        endpoint: String,
        certificate: String,
        entity_id: String,
    },
}

impl Provider {
    pub(super) fn configuration(
        &self,
    ) -> Result<(&'static str, Document, Option<Document>), Error> {
        let invalid = Error::Invalid("Complete the required provider fields.");
        let https = |s: &str| {
            reqwest::Url::parse(s).is_ok_and(|u| {
                u.scheme() == "https"
                    && u.host().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.fragment().is_none()
            })
        };
        Ok(match self {
            Self::Github { client_id, secret }
            | Self::Google { client_id, secret }
            | Self::Oidc {
                client_id, secret, ..
            } => {
                if client_id.trim().is_empty() || secret.is_empty() {
                    return Err(invalid);
                }
                let mut row = doc! {"clientId":client_id,"secret":secret};
                let name = match self {
                    Self::Oidc { metadata, .. } => {
                        let bad = || {
                            Error::Invalid("Enter a valid HTTPS OpenID Connect discovery document.")
                        };
                        let metadata = serde_json::from_str(metadata).map_err(|_| bad())?;
                        let config = crate::oidc::Configuration {
                            metadata,
                            authentication: crate::oidc::ClientAuthentication::Basic,
                            scopes: vec!["openid".into(), "profile".into(), "email".into()],
                        };
                        if !https(config.metadata.issuer().as_str()) {
                            return Err(bad());
                        }
                        config.validate().map_err(|_| bad())?;
                        row.insert(
                            "issuer",
                            mongodb::bson::serialize_to_document(&config.metadata)
                                .map_err(|_| bad())?,
                        );
                        row.insert("clientAuthMethod", "client_secret_basic");
                        "oidc"
                    }
                    Self::Github { .. } => "github",
                    _ => "google",
                };
                (name, doc! {}, Some(row))
            }
            Self::Email {
                hostname,
                port,
                username,
                password,
                sender,
                secure,
                ca_pem,
            } => {
                if reqwest::Url::parse(&format!("smtp://{hostname}"))
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .as_deref()
                    != Some(hostname)
                    || *port == 0
                    || username.is_empty() != password.is_empty()
                    || !crate::mail::valid_email(sender)
                {
                    return Err(invalid);
                }
                let ca_pem = ca_pem.as_deref().unwrap_or_default();
                if !crate::mail::valid_relay_ca(ca_pem) {
                    return Err(Error::Invalid(
                        "Enter a valid SMTP CA certificate in PEM format.",
                    ));
                }
                let mut relay = doc! {"hostname":hostname,"port":i32::from(*port),"auth":{"user":username,"pass":password},"returnAddress":sender};
                if let Some(secure) = secure {
                    relay.insert("secure", *secure);
                }
                if !ca_pem.is_empty() {
                    relay.insert("caPem", ca_pem);
                }
                ("emailToken", doc! {"smtpConfig":relay}, None)
            }
            Self::Ldap {
                url,
                base,
                attribute,
                bind_dn,
                password,
                ca,
            } => {
                if !reqwest::Url::parse(url).is_ok_and(|u| {
                    u.scheme() == "ldaps"
                        && u.host().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                }) || base.trim().is_empty()
                    || bind_dn.trim().is_empty()
                    || password.is_empty()
                    || attribute.is_empty()
                    || !attribute
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b".-;".contains(&c))
                {
                    return Err(invalid);
                }
                if !ca.is_empty() {
                    super::ldap::ca_roots(ca)?;
                }
                (
                    "ldap",
                    doc! {"ldapUrl":url,"ldapBase":base,"ldapSearchUsername":attribute,"ldapSearchBindDn":bind_dn,"ldapSearchBindPassword":password,"ldapCaCert":ca,"ldapNameField":"cn"},
                    None,
                )
            }
            Self::Saml {
                endpoint,
                certificate,
                entity_id,
            } => {
                use rustls::pki_types::{pem::PemObject, CertificateDer};
                if !https(endpoint)
                    || CertificateDer::from_pem_slice(certificate.as_bytes()).is_err()
                {
                    return Err(invalid);
                }
                let mut fields = doc! {"samlEntryPoint":endpoint,"samlPublicCert":certificate};
                if !entity_id.is_empty() {
                    fields.insert("samlEntityId", entity_id);
                }
                ("saml", fields, None)
            }
        })
    }
}

impl Repository {
    pub(crate) async fn setup_account(&self, token: &str) -> Result<serde_json::Value, Error> {
        let account = self.authorize(token).await?;
        Ok(
            serde_json::json!({"id":account.account_id,"name":account.name,"picture":account.picture}),
        )
    }
    pub(crate) async fn issue_setup_session(&self) -> Result<String, Error> {
        let token = login::secret()?;
        self.db.collection::<Document>("setupSession").replace_one(doc!{"_id":"current-session"},doc!{"_id":"current-session","creationDate":DateTime::now(),"hashedSessionId":token_hash(&token)})
            .upsert(true).await.map_err(storage_error("setup.issue"))?;
        Ok(token)
    }
    pub(crate) async fn check_setup(&self, token: &str) -> Result<(), Error> {
        self.find("setupSession", active(token))
            .await?
            .ok_or_else(denied)?;
        Ok(())
    }
    pub(crate) async fn configure_setup(
        &self,
        token: &str,
        provider: Provider,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("setup.start"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("setup.start"))?;
        let guard = self
            .db
            .collection::<Document>("setupSession")
            .update_one(active(token), doc! {"$inc":{"revision":1}})
            .session(&mut tx)
            .await
            .map_err(storage_error("setup.authorize"))?;
        if guard.matched_count != 1 {
            return Err(denied());
        }
        let (name, mut settings, service) = provider.configuration()?;
        if let Some(service) = service {
            self.db
                .collection::<Document>("meteor_accounts_loginServiceConfiguration")
                .update_one(doc! {"service":name}, doc! {"$set":service})
                .upsert(true)
                .session(&mut tx)
                .await
                .map_err(storage_error("setup.oauth"))?;
        }
        settings.insert(name, true);
        self.ldap_settings_edited(&mut tx, &settings).await?;
        for (key, value) in settings {
            let update = if key == "smtpConfig"
                && matches!(
                    provider,
                    Provider::Email {
                        secure: None,
                        ca_pem: None,
                        ..
                    }
                ) {
                // Older setup clients submit only the original relay fields.
                let mut set = Document::new();
                for (field, data) in value.as_document().expect("SMTP configuration document") {
                    set.insert(format!("value.{field}"), data.clone());
                }
                doc! {"$set":set}
            } else {
                doc! {"$set":{"value":value}}
            };
            self.db
                .collection::<Document>("settings")
                .update_one(doc! {"_id":key}, update)
                .upsert(true)
                .session(&mut tx)
                .await
                .map_err(storage_error("setup.settings"))?;
        }
        commit_once_more_if_unknown(&mut tx).await
    }
    pub(crate) async fn claim_setup(
        &self,
        setup: &str,
        login: &str,
        expected: &str,
    ) -> Result<(), Error> {
        let mut write = self.begin_write(login).await?;
        let (tx, account) = write.parts();
        if account.account_id != expected
            || account.user.contains_key("expires")
            || account
                .user
                .get_array("loginCredentials")
                .map_or(true, Vec::is_empty)
        {
            return Err(denied());
        }
        let used = self
            .db
            .collection::<Document>("setupSession")
            .delete_one(active(setup))
            .session(&mut *tx)
            .await
            .map_err(storage_error("setup.consume"))?;
        if used.deleted_count != 1 {
            return Err(denied());
        }
        self.db
            .collection::<Document>("users")
            .update_one(
                doc! {"_id":expected},
                doc! {"$set":{"isAdmin":true,"signupKey":"admin"}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("setup.promote"))?;
        write.finish(Ok(())).await
    }
}

#[cfg(test)]
mod ldap_setup_tests {
    use super::Provider;

    #[test]
    fn ldap_setup_validates_custom_trust_before_saving() {
        let provider = |ca: &str| Provider::Ldap {
            url: "ldaps://ldap.example.test".into(),
            base: "dc=example".into(),
            attribute: "uid".into(),
            bind_dn: "cn=service".into(),
            password: "secret".into(),
            ca: ca.into(),
        };
        assert!(provider("").configuration().is_ok());
        assert!(provider("not a certificate").configuration().is_err());
        assert!(
            provider("-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----")
                .configuration()
                .is_err()
        );
    }
}
