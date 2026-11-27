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
        let Some(email) = self
            .account_settings(token)
            .await?
            .emails
            .into_iter()
            .find(|e| e.primary)
        else {
            return Ok(());
        };
        let Ok(entry) = directory
            .lookup("mail", &email.email, None, vec![attribute])
            .await
        else {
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
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let current = self.account_settings_projection(&account.user, tx).await?;
            if current
                .emails
                .iter()
                .any(|e| e.primary && e.email == email.email)
            {
                self.db
                    .collection::<Document>("users")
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
