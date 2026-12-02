//! Redeem a local bearer capability by creating a child sealed to the requester.
use super::*;
use reqwest::Url;

fn api_token(link: &str, wildcard: &str) -> Result<String, Error> {
    if link.len() > 16384 {
        return Err(Error::Invalid("Capability link is too long."));
    }
    let url = Url::parse(link.trim()).map_err(|_| {
        Error::Invalid("Paste a complete API capability link, including its #token.")
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid(
            "Use an HTTP or HTTPS capability link without embedded credentials.",
        ));
    }
    let token = url
        .fragment()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid(
            "The capability link must include its #token.",
        ))?;
    // The platform compares wildcard hostnames independently of the listener port.
    let wildcard = wildcard
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = url.host_str().unwrap_or("");
    if host != wildcard.replace('*', "api") {
        let hash = super::super::hash(&format!("x{token}"));
        if host != wildcard.replace('*', &format!("api-{}", &hash[..32])) {
            return Err(Error::Invalid(
                "Use a capability link from this server with a matching API hostname.",
            ));
        }
    }
    Ok(token.to_owned())
}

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

    pub(crate) async fn redeem_powerbox_webkey(
        &self,
        login: &str,
        chain: &[String],
        link: &str,
        child: &str,
    ) -> Result<(), Error> {
        let source = api_token(link, &self.wildcard)?;
        let parent = token_hash(&source);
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
                    grant.insert("parentTokenKey",http::encrypt(child,&source)?);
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_local_api_links_bound_to_the_fragment() {
        let wildcard = "box-*.example.test:7443";
        let token = "abc";
        let digest = super::super::super::hash("xabc");
        for host in ["api".to_owned(), format!("api-{}", &digest[..32])] {
            assert_eq!(
                api_token(
                    &format!("https://box-{host}.example.test:443/#{token}"),
                    wildcard
                )
                .unwrap(),
                token
            );
        }
        for url in [
            "https://box-api.example.test",
            "https://user@box-api.example.test/#abc",
            "https://box-api-deadbeef.example.test/#abc",
            "https://box-api.example.test.other/#abc",
            "ftp://box-api.example.test/#abc",
            "https://box-ui.example.test/shared/abc",
        ] {
            assert!(api_token(url, wildcard).is_err());
        }
    }
}
