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
    pub(crate) async fn pending_dns_cleanup(
        &self,
    ) -> Result<Option<mongodb::bson::Document>, Error> {
        self.find("rustShellAcmeCleanup", doc! {"_id":"pending"})
            .await
    }
    pub(crate) async fn record_dns_cleanup(
        &self,
        provider: &mongodb::bson::Document,
        zone: &str,
        host: &str,
        value: &str,
    ) -> Result<(), Error> {
        self.db
            .collection("rustShellAcmeCleanup")
            .insert_one(
                doc! {"_id":"pending","provider":provider,"zone":zone,"host":host,"txt":value},
            )
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }
    pub(crate) async fn finish_dns_cleanup(&self, host: &str, value: &str) -> Result<(), Error> {
        self.db
            .collection::<mongodb::bson::Document>("rustShellAcmeCleanup")
            .delete_one(doc! {"_id":"pending","host":host,"txt":value})
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }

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

    pub(crate) async fn certificate_record(
        &self,
    ) -> Result<Option<mongodb::bson::Document>, Error> {
        self.find("settings", doc! {"_id":"tlsKeys"}).await
    }

    pub(crate) async fn install_certificate(
        &self,
        old: Option<mongodb::bson::Document>,
        key: &str,
        chain: &str,
    ) -> Result<(), Error> {
        let settings = self.db.collection::<mongodb::bson::Document>("settings");
        let value = doc! {"key":key, "certChain":chain};
        match old {
            None => {
                settings
                    .insert_one(doc! {"_id":"tlsKeys","value":value})
                    .await
                    .map_err(|_| unavailable())?;
            }
            Some(row) => {
                let expected = match row.get("value") {
                    Some(value) => doc! {"$exists":true, "$eq":value.clone()},
                    None => doc! {"$exists":false},
                };
                let changed = settings
                    .update_one(
                        doc! {"_id":"tlsKeys","value":expected},
                        doc! {"$set":{"value":value}},
                    )
                    .await
                    .map_err(|_| unavailable())?;
                if changed.matched_count != 1 {
                    return Err(unavailable());
                }
            }
        }
        Ok(())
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

    pub(crate) async fn clear_certificate_dates(&self) -> Result<(), Error> {
        self.db
            .collection::<mongodb::bson::Document>("settings")
            .update_one(
                doc! {"_id":"tlsStatus"},
                doc! {"$unset":{"value.expires":"","value.renewAt":""}},
            )
            .await
            .map_err(|_| unavailable())?;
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
    use crate::sandstorm_capnp::{
        backend_capnp::gateway_router,
        shell_services_capnp::{shell_services, tls_key_source},
    };
    use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
    use mongodb::bson::Document;
    use std::time::Duration;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn dns_cleanup_retains_original_provider_and_fences_acknowledgment() {
        let (_directory, _db, repo) = super::super::test_replica::fixture().await;
        let original = doc! {"name":"cloudflare","options":{"token":"fixture"}};
        repo.record_dns_cleanup(&original, "example.test", "one.example.test", "first")
            .await
            .unwrap();
        repo.store_acme_challenge("duckdns", &serde_json::json!({"token":"new"}))
            .await
            .unwrap();
        assert!(repo
            .record_dns_cleanup(&original, "example.test", "two.example.test", "second")
            .await
            .is_err());
        repo.finish_dns_cleanup("one.example.test", "other")
            .await
            .unwrap();
        let job = repo.pending_dns_cleanup().await.unwrap().unwrap();
        assert_eq!(job.get_document("provider").unwrap(), &original);
        assert_eq!(job.get_str("zone").unwrap(), "example.test");
        repo.finish_dns_cleanup("one.example.test", "first")
            .await
            .unwrap();
        assert!(repo.pending_dns_cleanup().await.unwrap().is_none());
    }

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
                tokio::task::spawn_local(crate::shell_services::serve(
                    listener,
                    repo.clone(),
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
                let services: shell_services::Client = shell_services::Client {
                    client: source.client.clone(),
                };
                let request = services.app_router_request();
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
                let damaged = repo.certificate_record().await.unwrap();
                repo.install_certificate(damaged.clone(), "repaired", "replacement")
                    .await
                    .unwrap();
                assert!(repo
                    .install_certificate(damaged, "stale", "other")
                    .await
                    .is_err());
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
