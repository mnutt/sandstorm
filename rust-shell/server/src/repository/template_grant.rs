//! A client offer issues a webkey from the account bound to an open grain lease.
use super::{error::storage_error, hash, token_hash, writes::retry_aborted, Error, Repository};
use mongodb::bson::{doc, serialize_to_document, Bson, DateTime, Document};
use serde_json::Value;

fn dav_class(class: &str) -> bool {
    (!class.is_empty()
        && class
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)))
        || (class.starts_with('<')
            && class.ends_with('>')
            && class.bytes().all(|c| c.is_ascii_graphic()))
}

// The RPC decoder supplies typed strings. Enforce the Meteor issuer's HTTP header/path
// grammar and its JSON.stringify(...).length bound (UTF-16 code units).
fn discovery_fields(value: &Value) -> Result<Document, Error> {
    let invalid = Error::Invalid("Invalid API discovery metadata.");
    if value.to_string().encode_utf16().count() > 4096 {
        return Err(Error::Invalid("API discovery metadata exceeds 4 KiB."));
    }
    let mut host = Document::new();
    if let Some(options) = value.get("options") {
        let valid = options["dav"].as_array().is_some_and(|classes| {
            classes
                .iter()
                .all(|class| class.as_str().is_some_and(dav_class))
        });
        if !valid {
            return Err(invalid);
        }
        host.insert(
            "options",
            serialize_to_document(options).map_err(|_| invalid)?,
        );
    }
    if let Some(resources) = value.get("resources").and_then(Value::as_object) {
        let mut fields = Document::new();
        for (path, resource) in resources {
            if !path.starts_with('/')
                || !path.bytes().all(|c| c.is_ascii_graphic())
                || ["type", "encoding", "language"]
                    .iter()
                    .filter_map(|key| resource.get(*key))
                    .any(|field| {
                        !field
                            .as_str()
                            .is_some_and(|s| s.bytes().all(|c| (32..=126).contains(&c)))
                    })
            {
                return Err(Error::Invalid("Invalid API discovery path or header."));
            }
            fields.insert(
                super::api_hosts::resource_key(path),
                serialize_to_document(resource)
                    .map_err(|_| Error::Invalid("Invalid API discovery resource."))?,
            );
        }
        host.insert("resources", fields);
    }
    Ok(host)
}

impl Repository {
    /// Work in bounded transactions. Membership is checked again in the deleting snapshot
    /// so a concurrent first use or renewal retains both the grant and its discovery record.
    pub(crate) async fn expire_unused_offer_grants(&self) -> Result<(), Error> {
        use futures::TryStreamExt;
        let expired = doc! {"expiresIfUnused":{"$lte":DateTime::now()},
        "owner.webkey":{"$exists":true}, "objectId":{"$exists":false}, "frontendRef":{"$exists":false}};
        loop {
            let ids = self
                .db
                .collection::<Document>("apiTokens")
                .find(expired.clone())
                .projection(doc! {"_id":1})
                .limit(128)
                .await
                .map_err(storage_error("template.expired"))?
                .map_ok(|row| row.get("_id").unwrap().clone())
                .try_collect::<Vec<_>>()
                .await
                .map_err(storage_error("template.expired"))?;
            if ids.is_empty() {
                return Ok(());
            }
            let mut batch = expired.clone();
            batch.insert("_id", doc! {"$in":ids});
            self.remove_offer_batch(&batch).await?;
        }
    }

    pub(crate) async fn remove_undelivered_offer(&self, id: &str) -> Result<(), Error> {
        self.remove_offer_batch(&doc! {"_id":id}).await
    }

    async fn remove_offer_batch(&self, query: &Document) -> Result<(), Error> {
        retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("template.remove"))?;
            tx.start_transaction()
                .read_concern(mongodb::options::ReadConcern::snapshot())
                .await
                .map_err(storage_error("template.remove"))?;
            self.remove_tokens(query.clone(), &mut tx).await?;
            super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    pub(crate) async fn issue_template_grant(
        &self,
        login: &str,
        lease: &str,
        options: &Value,
    ) -> Result<(String, String), Error> {
        let discovery = options
            .get("unauthenticated")
            .map(discovery_fields)
            .transpose()?;
        let role = serialize_to_document(&options["roleAssignment"])
            .map_err(|_| Error::Invalid("Invalid template role."))?;
        let label = options["petname"]
            .as_str()
            .ok_or(Error::Invalid("Invalid template label."))?;
        let sharing = options["forSharing"]
            .as_bool()
            .ok_or(Error::Invalid("Invalid template grant."))?;
        let secret = super::login::secret()?;
        let id = token_hash(&secret);
        let host_hash = hash(&format!("x{secret}"));
        let host_id = &host_hash[..32];
        retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let grain = self.lock_sharing_grain(tx, login, lease, &account.account_id).await?;
                let now = DateTime::now();
                let mut grant = doc! {"_id":&id, "grainId":grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?,
                    "accountId":&account.account_id, "petname":label, "roleAssignment":&role,
                    "owner":{"webkey":Bson::Null}, "forSharing":sharing, "created":now, "expires":Bson::Null,
                    "expiresIfUnused":DateTime::from_millis(now.timestamp_millis() + 300_000)};
                if let Some(mut host) = discovery.clone() {
                    host.insert("_id", host_id);
                    host.insert("hash2", token_hash(&id));
                    self.db.collection::<Document>("apiHosts").insert_one(host).session(&mut *tx)
                        .await.map_err(storage_error("template.discovery"))?;
                    grant.insert("hasApiHost", true);
                }
                self.db.collection::<Document>("apiTokens").insert_one(grant).session(&mut *tx)
                    .await.map_err(storage_error("template.grant"))?;
                Ok(())
            }.await;
            write.finish(outcome).await
        }).await?;
        Ok((
            secret,
            self.wildcard.replace('*', &format!("api-{host_id}")),
        ))
    }
}

#[cfg(test)]
mod tests;
