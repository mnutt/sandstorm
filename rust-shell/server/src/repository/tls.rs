use super::{unavailable, Error, Repository};
use mongodb::bson::doc;
use sha2::{Digest, Sha256};

// Deliberately no Debug: this value contains the server's private key.
pub struct TlsKeys {
    pub version: String,
    pub key: String,
    pub cert_chain: String,
}
impl Repository {
    pub(crate) async fn store_acme_challenge(
        &self,
        name: &str,
        options: &serde_json::Value,
    ) -> Result<(), Error> {
        let options = mongodb::bson::serialize_to_document(options).map_err(|_| unavailable())?;
        self.db
            .collection::<mongodb::bson::Document>("settings")
            .update_one(
                doc! {"_id":"acmeChallenge"},
                doc! {"$set":{"value":{"module":name,"options":options}}},
            )
            .upsert(true)
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }
    pub(crate) async fn acme_challenge(
        &self,
    ) -> Result<Option<(String, serde_json::Value)>, Error> {
        self.find("settings", doc! {"_id":"acmeChallenge"})
            .await?
            .map(|row| {
                let value = row.get_document("value").map_err(|_| unavailable())?;
                let name = value
                    .get_str("module")
                    .map_err(|_| unavailable())?
                    .to_owned();
                let options = value.get_document("options").map_err(|_| unavailable())?;
                Ok((
                    name,
                    serde_json::to_value(options).map_err(|_| unavailable())?,
                ))
            })
            .transpose()
    }

    pub(crate) async fn store_acme_account(
        &self,
        account: mongodb::bson::Document,
    ) -> Result<(), Error> {
        self.db
            .collection::<mongodb::bson::Document>("settings")
            .update_one(doc! {"_id":"acmeAccount"}, doc! {"$set":{"value":account}})
            .upsert(true)
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }

    pub(crate) async fn acme_account(&self) -> Result<Option<mongodb::bson::Document>, Error> {
        self.find("settings", doc! {"_id":"acmeAccount"})
            .await?
            .map(|row| {
                row.get_document("value")
                    .cloned()
                    .map_err(|_| unavailable())
            })
            .transpose()
    }

    pub(crate) async fn publish_certificate(
        &self,
        old: &TlsKeys,
        key: &str,
        chain: &str,
    ) -> Result<(), Error> {
        let settings = self.db.collection::<mongodb::bson::Document>("settings");
        let value = doc! {"key":key, "certChain":chain};
        if old.cert_chain.is_empty() {
            settings
                .insert_one(doc! {"_id":"tlsKeys","value":value})
                .await
                .map_err(|_| unavailable())?;
        } else {
            let result = settings
                .update_one(
                    doc! {"_id":"tlsKeys","value.certChain":&old.cert_chain,"value.key":&old.key},
                    doc! {"$set":{"value":value}},
                )
                .await
                .map_err(|_| unavailable())?;
            if result.matched_count == 0 {
                return Err(unavailable());
            }
        }
        Ok(())
    }

    pub(crate) async fn tls_status(&self, fields: mongodb::bson::Document) -> Result<(), Error> {
        self.db
            .collection::<mongodb::bson::Document>("settings")
            .update_one(doc! {"_id":"tlsStatus"}, doc! {"$set":fields})
            .upsert(true)
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }

    pub async fn tls_keys(&self, after: &str) -> Result<TlsKeys, Error> {
        let mut changes = self.tls_changes.subscribe();
        loop {
            let observed = *changes.borrow_and_update();
            if !observed.ready {
                return Err(unavailable());
            }
            let record = self.find("settings", doc! {"_id":"tlsKeys"}).await?;
            let (key, cert_chain) = match record.as_ref() {
                None => (String::new(), String::new()),
                Some(record) => {
                    let value = record.get_document("value").map_err(|_| unavailable())?;
                    let key = value.get_str("key").map_err(|_| unavailable())?;
                    let chain = value.get_str("certChain").map_err(|_| unavailable())?;
                    if key.is_empty() || chain.is_empty() {
                        return Err(unavailable());
                    }
                    (key.to_owned(), chain.to_owned())
                }
            };
            let mut hash = Sha256::new();
            hash.update((key.len() as u64).to_le_bytes());
            hash.update(key.as_bytes());
            hash.update(cert_chain.as_bytes());
            let version: String = hash
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            if !changes.borrow().ready {
                return Err(unavailable());
            }
            if changes.borrow().epoch != observed.epoch {
                continue;
            }
            if version != after {
                return Ok(TlsKeys {
                    version,
                    key,
                    cert_chain,
                });
            }
            changes.changed().await.map_err(|_| unavailable())?;
        }
    }
}
