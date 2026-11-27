//! Shared-link inspection is read-only. Opening a session independently checks
//! the webkey and proves its permissions in the gateway.
use super::{
    presentation::{at, truth},
    storage_error, token_hash, Error, Repository,
};
use mongodb::bson::{doc, Bson, DateTime, Document};

impl Repository {
    /// A direct grant from the current owner needs no downstream graph proof.
    /// Delegate other valid webkeys to the full permission evaluator.
    pub async fn inspect_direct_link(&self, webkey: &str) -> Result<Option<(String, bool)>, Error> {
        if webkey.is_empty()
            || webkey.len() > 256
            || !webkey
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::SharedLinkUnavailable);
        }
        let mut snapshot = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("shared_links.snapshot"))?;
        let token = self.db.collection::<Document>("apiTokens")
            .find_one(doc! {"_id":token_hash(webkey)})
            .projection(doc! {"grainId":1,"accountId":1,"owner":1,"forSharing":1,"revoked":1,"trashed":1,"suspended":1,
                "objectId":1,"frontendRef":1,"parentToken":1,"requirements":1,"expires":1,"expiresIfUnused":1})
            .session(&mut snapshot).await.map_err(storage_error("shared_links.token"))?.ok_or(Error::SharedLinkUnavailable)?;
        let now = DateTime::now();
        let unexpired = |key| match token.get(key) {
            None | Some(Bson::Null) => true,
            Some(Bson::DateTime(expiry)) => *expiry > now,
            _ => false,
        };
        if truth(token.get("revoked"))
            || truth(token.get("suspended"))
            || token.contains_key("trashed")
            || token.contains_key("objectId")
            || truth(token.get("frontendRef"))
            || !unexpired("expires")
            || !unexpired("expiresIfUnused")
        {
            return Err(Error::SharedLinkUnavailable);
        }
        if !token.get_bool("forSharing").unwrap_or(false)
            || token.get_document("owner").ok() != Some(&doc! {"webkey":Bson::Null})
            || token.contains_key("parentToken")
            || token.contains_key("requirements")
        {
            return Ok(None);
        }
        let grain_id = token
            .get_str("grainId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":grain_id,"trashed":{"$exists":false}})
            .projection(doc! {"userId":1,"title":1,"suspended":1})
            .session(&mut snapshot)
            .await
            .map_err(storage_error("shared_links.grain"))?
            .ok_or(Error::SharedLinkUnavailable)?;
        if truth(grain.get("suspended")) {
            return Err(Error::SharedLinkUnavailable);
        }
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        if owner.is_empty() || token.get_str("accountId").ok() != Some(owner) {
            return Ok(None);
        }
        let setting = self
            .db
            .collection::<Document>("settings")
            .find_one(doc! {"_id":"organizationSettings"})
            .projection(doc! {"value.disallowGuests":1})
            .session(&mut snapshot)
            .await
            .map_err(storage_error("shared_links.guests"))?;
        let guests_allowed = !truth(setting.as_ref().and_then(|s| at(s, "value.disallowGuests")));
        Ok(Some((
            grain.get_str("title").unwrap_or("Shared grain").into(),
            guests_allowed,
        )))
    }
}
