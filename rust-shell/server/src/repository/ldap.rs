//! Directory lookup happens before opening a Mongo transaction.
use super::{error::storage_error, presentation::string, Error, Repository};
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

mod resume;
pub(super) use resume::quota_recent;

pub(super) fn ca_roots(ca: &str) -> Result<RootCertStore, Error> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca.as_bytes()) {
        roots
            .add(cert.map_err(|_| Error::Invalid("Invalid LDAP CA certificate."))?)
            .map_err(|_| Error::Invalid("Invalid LDAP CA certificate."))?;
    }
    if roots.is_empty() {
        return Err(Error::Invalid("Missing LDAP CA certificate."));
    }
    Ok(roots)
}

pub struct Identity {
    directory: Directory,
    dn: String,
    username: String,
    attributes: Document,
    name: String,
}
const LOOKUP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
const DIRECTORY_SETTINGS: &[&str] = &[
    "ldap",
    "ldapUrl",
    "ldapBase",
    "ldapNamespace",
    "ldapSearchUsername",
    "ldapFilter",
    "ldapSearchBindDn",
    "ldapSearchBindPassword",
    "ldapCaCert",
    "ldapNameField",
    "ldapEmailField",
    "quotaLdapAttribute",
    "quotaLdapEnabled",
    "quotaEnabled",
];

#[derive(PartialEq)]
struct Directory(Document);
pub(super) fn directory_namespace(settings: &Document) -> String {
    match settings.get_str("ldapNamespace") {
        Ok(namespace) if !namespace.is_empty() => namespace.to_owned(),
        _ => super::hash(&format!(
            "{}\0{}",
            string(settings, "ldapUrl"),
            string(settings, "ldapBase")
        )),
    }
}

fn scoped_id(namespace: &str, dn: &str) -> String {
    format!("v1:{}", super::hash(&format!("{namespace}\0{dn}")))
}

impl Directory {
    fn value(&self, key: &str) -> &str {
        self.0.get_str(key).unwrap_or("")
    }
    async fn storage_quota(&self, email: &str) -> Option<f64> {
        let attribute = self.value("quotaLdapAttribute");
        let entry = self
            .lookup("mail", email, None, vec![attribute])
            .await
            .ok()?;
        entry
            .attrs
            .get(attribute)
            .filter(|v| v.len() == 1)?
            .first()?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| !v.is_nan())
    }
    async fn lookup(
        &self,
        field: &str,
        value: &str,
        password: Option<&str>,
        attributes: Vec<&str>,
    ) -> Result<SearchEntry, Error> {
        tokio::time::timeout(
            LOOKUP_DEADLINE,
            self.lookup_until_complete(field, value, password, attributes),
        )
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn lookup_until_complete(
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
            let roots = ca_roots(ca)?;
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
    // Admin/setup writers in both shells advance this generation in the same
    // transaction as the setting change, including insertion of a new setting.
    pub(super) async fn ldap_settings_edited(
        &self,
        tx: &mut ClientSession,
        fields: &Document,
    ) -> Result<(), Error> {
        if fields
            .keys()
            .any(|k| DIRECTORY_SETTINGS.contains(&k.as_str()))
        {
            self.db
                .collection::<Document>("settings")
                .update_one(
                    doc! {"_id":"ldap"},
                    doc! {"$inc":{"ldapConfigGeneration":1}},
                )
                .upsert(true)
                .session(tx)
                .await
                .map_err(storage_error("ldap.config_generation"))?;
        }
        Ok(())
    }

    async fn directory(&self) -> Result<Directory, Error> {
        let mut session = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("ldap.session"))?;
        self.directory_in_session(&mut session).await
    }

    async fn directory_in_session(&self, session: &mut ClientSession) -> Result<Directory, Error> {
        let mut cursor = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":DIRECTORY_SETTINGS.to_vec()}})
            .projection(doc! {"value":1,"ldapConfigGeneration":1})
            .session(&mut *session)
            .await
            .map_err(storage_error("ldap.settings"))?;
        let mut values = Document::new();
        while let Some(row) = cursor
            .next(&mut *session)
            .await
            .transpose()
            .map_err(storage_error("ldap.settings"))?
        {
            if row.get_str("_id").ok() == Some("ldap") {
                if let Some(generation) = row.get("ldapConfigGeneration") {
                    values.insert("generation", generation.clone());
                }
            }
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
        let identity = self.verify_ldap(username, password).await?;
        self.login_with_directory_identity(&identity, previous)
            .await
    }

    pub async fn link_ldap_credential(
        &self,
        session_token: &str,
        username: &str,
        password: &str,
    ) -> Result<crate::read_model::AccountSettings, Error> {
        self.authorize(session_token).await?;
        let identity = self.verify_ldap(username, password).await?;
        self.link_provider_credential(
            session_token,
            super::oauth::ProviderIdentity::Ldap(&identity),
        )
        .await
    }

    async fn verify_ldap(&self, username: &str, password: &str) -> Result<Identity, Error> {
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
        Ok(Identity {
            directory,
            dn: entry.dn,
            username: username.into(),
            name,
            attributes,
        })
    }
    pub(super) async fn ldap_credential(
        &self,
        tx: &mut ClientSession,
        identity: &Identity,
    ) -> Result<Document, Error> {
        if self.directory_in_session(tx).await? != identity.directory {
            return Err(Error::Invalid("LDAP configuration changed. Sign in again."));
        }
        let users = self.db.collection::<Document>("users");
        if users
            .find_one(doc! {"services.ldap.id": &identity.dn, "type":"credential"})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("ldap.legacy_id"))?
            .is_some()
        {
            return Err(Error::Invalid(
                "Ask your administrator to assign the existing LDAP credential to its directory.",
            ));
        }
        let namespace = directory_namespace(&identity.directory.0);
        let id = scoped_id(&namespace, &identity.dn);
        self.publish_provider_credential(
            tx,
            "ldap",
            doc! {"id":&id,"dn":&identity.dn,"namespace":namespace,"username":&identity.username,"rawAttrs":&identity.attributes},
            (&identity.name, &identity.username, "neutral"),
            &id,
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
        let Some(quota) = directory.storage_quota(email).await else {
            return Ok(());
        };
        super::writes::retry_aborted(|| self.cache_directory_quota(token, &directory, email, quota))
            .await
    }

    async fn cache_directory_quota(
        &self,
        token: &str,
        expected: &Directory,
        email: &str,
        quota: f64,
    ) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .publish_directory_quota(tx, &account.user, expected, Some(email), Some(quota))
            .await;
        write.finish(outcome).await
    }

    async fn publish_directory_quota(
        &self,
        tx: &mut ClientSession,
        user: &Document,
        expected: &Directory,
        email: Option<&str>,
        quota: Option<f64>,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("settings")
            .update_one(doc! {"_id":"ldap"}, doc! {"$inc":{"rustShellRevision":1}})
            .upsert(true)
            .session(&mut *tx)
            .await
            .map_err(storage_error("ldap.quota_config_guard"))?;
        if &self.directory_in_session(tx).await? != expected {
            return Ok(());
        }
        let current = self.account_settings_projection(user, tx).await?;
        if quota_email(&current) != email {
            return Ok(());
        }
        let users = self.db.collection::<Document>("users");
        let ids = current
            .credentials
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>();
        users.update_many(doc! {"_id":{"$in":ids},"loginCredentials":{"$exists":false},"type":{"$ne":"account"}},
            doc! {"$inc":{"rustShellWriteRevision":1}}).session(&mut *tx).await.map_err(storage_error("ldap.quota_credentials"))?;
        let mut fields = doc! {"rustLdapQuotaCheckedAt":mongodb::bson::DateTime::now()};
        if let Some(quota) = quota {
            fields.insert("cachedStorageQuota", quota);
        }
        users
            .update_one(
                doc! {"_id":user.get_str("_id").map_err(|_|Error::Unauthorized)?},
                doc! {"$set":fields},
            )
            .session(tx)
            .await
            .map_err(storage_error("ldap.quota"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::hash;

    #[test]
    fn ldap_identity_matches_meteor_and_survives_an_endpoint_move() {
        let mut config = doc! {"ldapUrl":"ldaps://directory.test","ldapBase":"dc=test"};
        let namespace = directory_namespace(&config);
        assert_eq!(
            namespace,
            "130d0eb8c56af48f97ee262d243693c2e1fb77344cbd2fd60d011e5dd2e3d792"
        );
        assert_eq!(
            scoped_id(&namespace, "uid=alice,dc=test"),
            "v1:cabc972c8ef7ad4bd26ca57ed1cfb304acb9f0df621a7a0d8a5965cece144716"
        );
        config.insert("ldapNamespace", &*namespace);
        config.insert("ldapUrl", "ldaps://new.test");
        assert_eq!(namespace, directory_namespace(&config));
        assert_ne!(
            scoped_id("another", "uid=alice,dc=test"),
            scoped_id(&namespace, "uid=alice,dc=test")
        );
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn assigning_a_legacy_dn_preserves_the_original_credential() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let users = repo.db.collection::<Document>("users");
        let dn = "uid=alice,dc=test";
        repo.db
            .collection::<Document>("settings")
            .insert_many([
                doc! {"_id":"ldap","value":true},
                doc! {"_id":"ldapNamespace","value":"staff"},
            ])
            .await
            .unwrap();
        users.insert_many([
            doc! {"_id":"old-id","type":"credential","profile":{},"services":{"ldap":{"id":dn}}},
            doc! {"_id":"owner","type":"account","loginCredentials":[{"id":"old-id"}]},
        ]).await.unwrap();
        let identity = Identity {
            directory: repo.directory().await.unwrap(),
            dn: dn.into(),
            username: "alice".into(),
            name: "Alice".into(),
            attributes: doc! {},
        };
        let mut tx = repo.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        assert!(matches!(
            repo.ldap_credential(&mut tx, &identity).await,
            Err(Error::Invalid(_))
        ));
        tx.abort_transaction().await.unwrap();
        let scoped = scoped_id("staff", dn);
        users.update_one(doc! {"_id":"old-id","type":"credential","services.ldap.id":dn},
            doc! {"$set":{"services.ldap.id":&scoped,"services.ldap.namespace":"staff","services.ldap.dn":dn}})
            .await.unwrap();
        tx.start_transaction().await.unwrap();
        let updated = repo.ldap_credential(&mut tx, &identity).await.unwrap();
        tx.commit_transaction().await.unwrap();
        assert_eq!(updated.get_str("_id").unwrap(), "old-id");
        assert_eq!(
            users
                .count_documents(doc! {"type":"credential"})
                .await
                .unwrap(),
            1
        );
        assert!(users
            .find_one(doc! {"_id":"owner","loginCredentials.id":"old-id"})
            .await
            .unwrap()
            .is_some());
    }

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
        let directory = repo.directory().await.unwrap();
        repo.cache_directory_quota(&token, &directory, email, 250.0)
            .await
            .unwrap();
        repo.db
            .collection::<Document>("settings")
            .update_one(
                doc! {"_id":"ldap"},
                doc! {"$inc":{"ldapConfigGeneration":1}},
            )
            .await
            .unwrap();
        repo.cache_directory_quota(&token, &directory, email, 999.0)
            .await
            .unwrap();
        let directory = repo.directory().await.unwrap();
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
        repo.cache_directory_quota(&token, &directory, email, 999.0)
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
