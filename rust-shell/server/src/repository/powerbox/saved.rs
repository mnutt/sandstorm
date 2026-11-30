//! Restore and drop grain-owned native driver tokens over the private backend RPC.
use super::*;

pub(crate) enum SavedDriver {
    Network(network::NetworkChoice, Document),
    Http(HttpGrant),
}

impl Repository {
    pub(crate) async fn drop_driver(&self, grain: &str, token: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("apiTokens")
            .delete_one(doc! {
                "_id":token_hash(token),
                "$expr":{"$and":[
                    {"$eq":["$owner", {"grain":"$owner.grain"}]},
                    {"$eq":["$owner.grain.grainId", {"$literal":grain}]}
                ]}
            })
            .await
            .map_err(storage_error("driver.drop"))?;
        Ok(())
    }
    pub(crate) async fn restore_driver(
        &self,
        grain: &str,
        token: &str,
    ) -> Result<SavedDriver, Error> {
        let hash = token_hash(token);
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("driver.restore"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("driver.restore"))?;
            let row = self.sharing_token(&mut tx, &hash).await?;
            let owner = row.get_document("owner").map_err(|_| Error::Forbidden)?;
            if owner.len() != 1 || string(owner, "grain.grainId") != grain || grain.is_empty() {
                return Err(Error::Forbidden);
            }
            let mut first = Vec::new();
            let mut parents = Vec::new();
            let root = self
                .authorized_object_root(&mut tx, row, &mut first, |row| {
                    parents.push(http::parent_link(row))
                })
                .await?
                .ok_or(Error::GrainUnavailable)?;
            let mut template = doc! {"parentToken":&hash,"requirements":[]};
            let driver = if let Some(kind) = network::from_root(&root)? {
                SavedDriver::Network(kind, template)
            } else if let Some(http) = at(&root, "frontendRef.http").and_then(Bson::as_document) {
                // The presented token unlocks the credential. A subsequent save
                // derives from this token so dropping it revokes the descendant.
                let mut grant = HttpGrant::open(token, &parents, http.clone(), Document::new())?;
                template.insert("parentTokenKey", token);
                grant.template = template;
                SavedDriver::Http(grant)
            } else {
                return Err(Error::GrainUnavailable);
            };
            self.consume_powerbox_first_uses(&mut tx, first).await?;
            writes::commit_once_more_if_unknown(&mut tx).await?;
            Ok(driver)
        })
        .await
    }
}
