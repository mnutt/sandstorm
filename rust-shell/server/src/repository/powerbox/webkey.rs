//! Delegate bearer UiViews by parent ID. Object and frontend capabilities
//! still use the platform's restore/save implementation.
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
    /// False selects the existing platform path exclusively for opaque capabilities.
    pub(crate) async fn redeem_view_webkey(
        &self,
        login: &str,
        chain: &[String],
        link: &str,
        child: &str,
    ) -> Result<bool, Error> {
        let parent = token_hash(&api_token(link, &self.wildcard)?);
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let row = self.sharing_token(tx, &parent).await?;
                if !row.contains_key("accountId")
                    || row.get_str("objectType").ok() != Some("missing")
                    || row.contains_key("frontendRef")
                {
                    return Ok(false);
                }
                let owner = self.powerbox_request_owner(tx, login, chain, &account.account_id).await?;
                let account = row.get_str("accountId").map_err(|_| Error::SharedLinkUnavailable)?.to_owned();
                let mut first_uses = Vec::new();
                let (_,grain,_) = Box::pin(self.authorize_bearer_view(tx, &parent, row, |id| first_uses.push(id.to_owned())))
                    .await?.ok_or(Error::SharedLinkUnavailable)?;
                let tokens = self.db.collection::<Document>("apiTokens");
                if !first_uses.is_empty() {
                    let count = first_uses.len() as u64;
                    let changed = tokens.update_many(doc! {"_id":{"$in":first_uses},"expiresIfUnused":{"$gt":DateTime::now()}},
                        doc! {"$unset":{"expiresIfUnused":""}}).session(&mut *tx).await.map_err(storage_error("powerbox.use_link"))?;
                    if changed.matched_count != count { return Err(Error::SharedLinkUnavailable); }
                }
                // A UiView chain has no encrypted capability payload. Its parent
                // ID is sufficient for restoration and keeps revocation transitive.
                tokens.insert_one(doc! {"_id":token_hash(child),"grainId":grain,"accountId":account,
                    "parentToken":&parent,"roleAssignment":{"allAccess":Bson::Null},"created":DateTime::now(),"owner":owner
                }).session(&mut *tx).await.map_err(storage_error("powerbox.delegate_view"))?;
                Ok(true)
            }.await;
            match outcome {
                Ok(false) => write.abort(Ok(false)).await,
                other => write.finish(other).await,
            }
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
