//! Directory lookup happens before opening a Mongo transaction.
use super::{error::storage_error, presentation::string, Error, Repository};
use futures::TryStreamExt;
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer},
    ClientConfig, RootCertStore,
};
use std::sync::Arc;

pub(super) struct Identity {
    directory: Directory,
    dn: String,
    username: String,
    attributes: Document,
    name: String,
}
struct Directory(Document);
impl Directory {
    fn value(&self, key: &str) -> &str {
        self.0.get_str(key).unwrap_or("")
    }
    async fn lookup(
        &self,
        field: &str,
        value: &str,
        password: Option<&str>,
        attributes: Vec<&str>,
    ) -> Result<SearchEntry, Error> {
        if value.is_empty() || password == Some("") {
            return Err(Error::Unauthorized);
        }
        if field.is_empty()
            || !field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b';'))
        {
            return Err(Error::Invalid("Invalid LDAP search attribute."));
        }
        let url = self.value("ldapUrl");
        if !url.starts_with("ldaps://") {
            return Err(Error::Invalid("LDAP requires an ldaps:// server URL."));
        }
        let bind_dn = self.value("ldapSearchBindDn");
        let bind_password = self.value("ldapSearchBindPassword");
        if bind_dn.trim().is_empty() || bind_password.is_empty() {
            return Err(Error::Invalid(
                "LDAP search account credentials are required.",
            ));
        }
        let mut settings = LdapConnSettings::new();
        let ca = self.value("ldapCaCert");
        if !ca.is_empty() {
            let mut roots = RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(ca.as_bytes()) {
                roots
                    .add(cert.map_err(|_| Error::Invalid("Invalid LDAP CA certificate."))?)
                    .map_err(|_| Error::Invalid("Invalid LDAP CA certificate."))?;
            }
            if roots.is_empty() {
                return Err(Error::Invalid("Missing LDAP CA certificate."));
            }
            settings = settings.set_config(Arc::new(
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            ));
        }
        let (connection, mut ldap) = LdapConnAsync::with_settings(settings, url)
            .await
            .map_err(|_| Error::Unavailable)?;
        tokio::spawn(connection.drive());
        let result = async {
            ldap.simple_bind(bind_dn, bind_password)
                .await
                .map_err(|_| Error::Unavailable)?
                .success()
                .map_err(|_| Error::Unavailable)?;
            let filter = self.value("ldapFilter");
            let filter = if filter.is_empty() {
                "(objectClass=*)"
            } else {
                filter
            };
            let filter = format!("(&{filter}({field}={}))", ldap3::ldap_escape(value));
            let (entries, _) = ldap
                .with_search_options(SearchOptions::new().sizelimit(1))
                .search(self.value("ldapBase"), Scope::Subtree, &filter, attributes)
                .await
                .map_err(|_| Error::Unavailable)?
                .success()
                .map_err(|_| Error::Unavailable)?;
            let entry =
                SearchEntry::construct(entries.into_iter().next().ok_or(Error::Unauthorized)?);
            if entry.dn.is_empty() {
                return Err(Error::Unauthorized);
            }
            if let Some(password) = password {
                ldap.simple_bind(&entry.dn, password)
                    .await
                    .map_err(|_| Error::Unavailable)?
                    .success()
                    .map_err(|_| Error::Unauthorized)?;
            }
            Ok(entry)
        }
        .await;
        let _ = ldap.unbind().await;
        result
    }
}
fn quota_email(settings: &crate::read_model::AccountSettings) -> Option<&str> {
    settings
        .emails
        .iter()
        .find(|e| e.primary && e.verified)
        .map(|e| e.email.as_str())
}

impl Repository {
    async fn directory(&self) -> Result<Directory, Error> {
        let keys = [
            "ldap",
            "ldapUrl",
            "ldapBase",
            "ldapSearchUsername",
            "ldapFilter",
            "ldapSearchBindDn",
            "ldapSearchBindPassword",
            "ldapCaCert",
            "ldapNameField",
            "quotaLdapAttribute",
        ];
        let mut cursor = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":keys}})
            .await
            .map_err(storage_error("ldap.settings"))?;
        let mut values = Document::new();
        while let Some(row) = cursor
            .try_next()
            .await
            .map_err(storage_error("ldap.settings"))?
        {
            if let Some(value) = row.get("value") {
                values.insert(string(&row, "_id"), value.clone());
            }
        }
        Ok(Directory(values))
    }
    pub async fn login_with_ldap(
        &self,
        username: &str,
        password: &str,
        previous: Option<&str>,
    ) -> Result<super::login::LoginSession, Error> {
        let directory = self.directory().await?;
        if !directory.0.get_bool("ldap").unwrap_or(false) {
            return Err(Error::Invalid("LDAP sign-in is disabled."));
        }
        let entry = directory
            .lookup(
                directory.value("ldapSearchUsername"),
                username,
                Some(password),
                vec!["*"],
            )
            .await?;
        let mut attributes = Document::new();
        let text = entry
            .attrs
            .into_iter()
            .map(|(k, values)| (k, values.into_iter().map(Bson::String).collect::<Vec<_>>()));
        let binary = entry.bin_attrs.into_iter().map(|(k, values)| {
            (
                k,
                values
                    .into_iter()
                    .map(|bytes| {
                        Bson::Binary(mongodb::bson::Binary {
                            subtype: mongodb::bson::spec::BinarySubtype::Generic,
                            bytes,
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        });
        for (key, mut values) in text.chain(binary) {
            if key
                .split(';')
                .next()
                .is_some_and(|attr| attr.eq_ignore_ascii_case("userPassword"))
            {
                continue;
            }
            let value = if values.len() == 1 {
                values.remove(0)
            } else {
                Bson::Array(values)
            };
            attributes.insert(key, value);
        }
        let name = attributes
            .get_str(directory.value("ldapNameField"))
            .unwrap_or(username)
            .to_owned();
        let identity = Identity {
            directory,
            dn: entry.dn,
            username: username.into(),
            name,
            attributes,
        };
        self.login_with_directory_identity(&identity, previous)
            .await
    }
    pub(super) async fn ldap_credential(
        &self,
        tx: &mut ClientSession,
        identity: &Identity,
    ) -> Result<Document, Error> {
        for key in [
            "ldapUrl",
            "ldapBase",
            "ldapFilter",
            "ldapSearchUsername",
            "ldapSearchBindDn",
            "ldapSearchBindPassword",
            "ldapCaCert",
        ] {
            if self.policy_setting(tx, key).await?.as_ref() != identity.directory.0.get(key) {
                return Err(Error::Invalid("LDAP configuration changed. Sign in again."));
            }
        }
        self.publish_provider_credential(
            tx,
            "ldap",
            doc! {"id":&identity.dn,"username":&identity.username,"rawAttrs":&identity.attributes},
            (&identity.name, &identity.username, "neutral"),
            &identity.dn,
        )
        .await
    }
    pub async fn refresh_directory_quota(&self, token: &str) -> Result<(), Error> {
        let directory = self.directory().await?;
        let attribute = directory.value("quotaLdapAttribute");
        if attribute.is_empty() {
            return Ok(());
        }
        let settings = self.account_settings(token).await?;
        let Some(email) = quota_email(&settings) else {
            return Ok(());
        };
        let Ok(entry) = directory.lookup("mail", email, None, vec![attribute]).await else {
            return Ok(());
        };
        let Some(quota) = entry
            .attrs
            .get(attribute)
            .filter(|v| v.len() == 1)
            .and_then(|v| v[0].trim().parse::<f64>().ok())
            .filter(|v| !v.is_nan())
        else {
            return Ok(());
        };
        self.cache_directory_quota(token, email, quota).await
    }

    async fn cache_directory_quota(
        &self,
        token: &str,
        email: &str,
        quota: f64,
    ) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let current = self.account_settings_projection(&account.user, tx).await?;
            if quota_email(&current) == Some(email) {
                // The account guard covers link/primary changes. Also serialize with
                // provider updates to the credentials used by this projection.
                let users = self.db.collection::<Document>("users");
                let ids = current.credentials.iter().map(|c| c.id.as_str()).collect::<Vec<_>>();
                users.update_many(doc! {"_id":{"$in":ids},"loginCredentials":{"$exists":false},"type":{"$ne":"account"}},
                    doc! {"$inc":{"rustShellWriteRevision":1}}).session(&mut *tx).await.map_err(storage_error("ldap.quota_credentials"))?;
                users
                    .update_one(
                        doc! {"_id":&account.account_id},
                        doc! {"$set":{"cachedStorageQuota":quota}},
                    )
                    .session(tx)
                    .await
                    .map_err(storage_error("ldap.quota"))?;
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::hash;

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn quota_retains_cache_when_verified_primary_is_lost_during_lookup() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let now = mongodb::bson::DateTime::now();
        let token = hash("quota-cookie");
        let email = "quota@example.org";
        let users = repo.db.collection::<Document>("users");
        users.insert_many([
            doc! {"_id":"account","type":"account","loginCredentials":[{"id":"cred"}],"cachedStorageQuota":100,
                "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
            doc! {"_id":"cred","type":"credential","services":{"oidc":{"id":"subject","email":email,"email_verified":true}},"unverifiedEmail":email},
        ]).await.unwrap();
        repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {
            "_id":hash(&token),"accountId":"account","loginHash":"login","expires":now.timestamp_millis()+3600000
        }).await.unwrap();
        repo.db
            .collection::<Document>("settings")
            .insert_one(doc! {"_id":"quotaLdapAttribute","value":"storage"})
            .await
            .unwrap();
        assert_eq!(
            quota_email(&repo.account_settings(&token).await.unwrap()),
            Some(email)
        );
        repo.cache_directory_quota(&token, email, 250.0)
            .await
            .unwrap();
        users
            .update_one(
                doc! {"_id":"cred"},
                doc! {"$unset":{"services.oidc.email_verified":1}},
            )
            .await
            .unwrap();
        let projected = repo.account_settings(&token).await.unwrap();
        assert!(projected.emails[0].primary && !projected.emails[0].verified);
        assert_eq!(quota_email(&projected), None);
        repo.cache_directory_quota(&token, email, 999.0)
            .await
            .unwrap();
        repo.refresh_directory_quota(&token).await.unwrap();
        assert_eq!(
            users
                .find_one(doc! {"_id":"account"})
                .await
                .unwrap()
                .unwrap()
                .get_f64("cachedStorageQuota")
                .unwrap(),
            250.0
        );
    }
}
