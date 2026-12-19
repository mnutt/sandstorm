//! Record first use of the links that contributed to a grant.
use super::*;

impl Repository {
    pub(in crate::repository) async fn consume_first_uses(
        &self,
        tx: &mut ClientSession,
        ids: Vec<String>,
    ) -> Result<(), Error> {
        if ids.is_empty() {
            return Ok(());
        }
        let count = ids.len() as u64;
        let changed = self
            .db
            .collection::<Document>("apiTokens")
            .update_many(
                doc! {"_id":{"$in":ids},"$expr":{"$and":[
                    {"$eq":[{"$type":"$expiresIfUnused"},"date"]},
                    {"$gt":["$expiresIfUnused","$$NOW"]}
                ]}},
                doc! {"$unset":{"expiresIfUnused":""}},
            )
            .session(tx)
            .await
            .map_err(storage_error("powerbox.use_link"))?;
        if changed.matched_count != count {
            return Err(Error::SharedLinkUnavailable);
        }
        Ok(())
    }

    // Build a temporary child for tests of existing grants and their parents.
    #[cfg(test)]
    pub(crate) async fn seed_powerbox_grant(
        &self,
        login: &str,
        chain: &[String],
        source: &str,
        child: &str,
    ) -> Result<(), Error> {
        let parent = token_hash(source);
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let row = self.sharing_token(tx, &parent).await?;
                let owner = self.powerbox_request_owner(tx, login, chain, &account.account_id).await?;
                let mut grant = doc! {"_id":token_hash(child),"parentToken":&parent,"created":DateTime::now(),"owner":owner};
                let mut first_uses = Vec::new();
                if row.contains_key("accountId") {
                    let account = row.get_str("accountId").map_err(|_| Error::SharedLinkUnavailable)?.to_owned();
                    let (_, grain, _) = Box::pin(self.authorize_bearer_view(tx, &parent, row, |id| first_uses.push(id.to_owned())))
                        .await?.ok_or(Error::SharedLinkUnavailable)?;
                    grant.extend(doc! {"grainId":grain,"accountId":account,"roleAssignment":{"allAccess":Bson::Null}});
                } else {
                    Box::pin(self.authorize_object_webkey(tx,row,&mut first_uses)).await?;
                    grant.insert("parentTokenKey",http::encrypt(child,source)?);
                }
                self.consume_first_uses(tx,first_uses).await?;
                let tokens = self.db.collection::<Document>("apiTokens");
                tokens.insert_one(grant).session(&mut *tx).await.map_err(storage_error("powerbox.delegate_webkey"))?;
                Ok(())
            }.await;
            write.finish(outcome).await
        }).await
    }
}
