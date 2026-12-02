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
        self.read_tls_keys(after, false).await
    }

    pub(crate) async fn watch_gateway_tls_keys(&self, after: &str) -> Result<TlsKeys, Error> {
        self.read_tls_keys(after, true).await
    }

    async fn read_tls_keys(&self, after: &str, wait_for_repair: bool) -> Result<TlsKeys, Error> {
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
                    let pair = record.get_document("value").ok().and_then(|value| {
                        Some((value.get_str("key").ok()?, value.get_str("certChain").ok()?))
                    });
                    let Some((key, chain)) =
                        pair.filter(|(key, chain)| !key.is_empty() && !chain.is_empty())
                    else {
                        if wait_for_repair {
                            // A malformed setting is neither a removal nor a transport failure.
                            changes.changed().await.map_err(|_| unavailable())?;
                            continue;
                        }
                        return Err(unavailable());
                    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandstorm_capnp::{backend_capnp::gateway_router, tls_capnp::tls_key_source};
    use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
    use mongodb::bson::Document;
    use std::time::Duration;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct Legacy;
    impl gateway_router::Server for Legacy {}

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn malformed_tls_revision_preserves_the_live_gateway_rpc_watch() {
        let (directory, _db, repo) = super::super::test_replica::fixture().await;
        let settings = repo.db.collection::<Document>("settings");
        settings
            .insert_one(doc! {"_id":"tlsKeys","value":{"key":"initial","certChain":"chain"}})
            .await
            .unwrap();
        repo.db
            .collection::<Document>("standaloneDomains")
            .insert_one(doc! {"_id":"registered.test","token":"fixture"})
            .await
            .unwrap();
        let mut changes = repo.tls_changes.subscribe();
        tokio::time::timeout(Duration::from_secs(5), changes.wait_for(|s| s.ready))
            .await
            .unwrap()
            .unwrap();
        let path = directory.path().join("gateway.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::task::LocalSet::new()
            .run_until(async {
                tokio::task::spawn_local(crate::tls::serve(
                    listener,
                    repo,
                    crate::backend::Backend::new(directory.path().join("unused")),
                ));
                let (read, write) = tokio::net::UnixStream::connect(path)
                    .await
                    .unwrap()
                    .into_split();
                let network = twoparty::VatNetwork::new(
                    read.compat(),
                    write.compat_write(),
                    rpc_twoparty_capnp::Side::Client,
                    crate::transport::options(),
                );
                let mut rpc = RpcSystem::new(Box::new(network), None);
                let source: tls_key_source::Client =
                    rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
                tokio::task::spawn_local(rpc);
                let first = source.watch_request().send().promise.await.unwrap();
                let mut request = source.app_router_request();
                request.get().set_legacy(capnp_rpc::new_client(Legacy));
                let router = request
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_router()
                    .unwrap();

                settings
                    .update_one(doc! {"_id":"tlsKeys"}, doc! {"$unset":{"value.key":""}})
                    .await
                    .unwrap();
                let mut watch = source.watch_request();
                watch
                    .get()
                    .set_after(first.get().unwrap().get_version().unwrap());
                let mut pending = watch.send().promise;
                assert!(
                    tokio::time::timeout(Duration::from_millis(75), &mut pending)
                        .await
                        .is_err()
                );
                let mut lookup = router.route_foreign_hostname_request();
                lookup.get().set_hostname("registered.test");
                assert!(matches!(
                    lookup
                        .send()
                        .promise
                        .await
                        .unwrap()
                        .get()
                        .unwrap()
                        .get_info()
                        .unwrap()
                        .which()
                        .unwrap(),
                    gateway_router::foreign_hostname_info::Standalone(())
                ));
                settings
                    .update_one(
                        doc! {"_id":"tlsKeys"},
                        doc! {"$set":{"value.key":"repaired"}},
                    )
                    .await
                    .unwrap();
                let repaired = tokio::time::timeout(Duration::from_secs(5), pending)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    repaired.get().unwrap().get_key().unwrap().to_str().unwrap(),
                    "repaired"
                );
            })
            .await;
    }
}
