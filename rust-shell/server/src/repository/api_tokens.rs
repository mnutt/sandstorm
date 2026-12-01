//! Admission and renewal of HTTP API webkeys.
use super::{
    presentation::truth, shared_links::Principal, storage_error, token_hash, Error, Repository,
};
use mongodb::bson::{doc, Bson, DateTime, Document};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiSessionGrant {
    pub grain_id: String,
    pub actor: Option<String>,
    pub expires: Option<DateTime>,
}

fn live_webkey(hash: &str) -> Document {
    let live = |field: &str| {
        doc! {"$or":[
            {"$in":[{"$type":field}, ["missing", "null"]]},
            {"$and":[{"$eq":[{"$type":field}, "date"]}, {"$gt":[field, "$$NOW"]}]}
        ]}
    };
    doc! {
        "_id":hash,
        "$or":[{"owner":{"$exists":false}}, {"owner":{"webkey":Bson::Null}}],
        "objectId":{"$exists":false}, "frontendRef":{"$exists":false},
        "revoked":{"$ne":true}, "suspended":{"$ne":true}, "trashed":{"$exists":false},
        "$expr":{"$and":[
            {"$eq":[{"$type":"$grainId"}, "string"]}, live("$expires"), live("$expiresIfUnused")
        ]}
    }
}

fn unused_deadline(replacement: Bson) -> Vec<Document> {
    vec![doc! {"$set":{"expiresIfUnused":{"$cond":[
        {"$eq":[{"$type":"$expiresIfUnused"}, "date"]}, replacement, "$expiresIfUnused"
    ]}}}]
}

impl Repository {
    pub(crate) async fn consume_api_token(
        &self,
        hash: &str,
    ) -> Result<Option<ApiSessionGrant>, Error> {
        // Mongo checks both deadlines and clears the unused deadline in the same write.
        self.db
            .collection::<ApiSessionGrant>("apiTokens")
            .find_one_and_update(live_webkey(hash), unused_deadline(Bson::Null))
            .projection(doc! {"_id":0,"grainId":1,"expires":1,
            "actor":{"$cond":["$forSharing", Bson::Null, "$accountId"]}})
            .await
            .map_err(storage_error("api_tokens.consume"))
    }

    /// Check the grant chain before asking any service to start the grain.
    pub(crate) async fn api_open_denial(
        &self,
        hash: &str,
        grant: &ApiSessionGrant,
    ) -> Result<Option<u16>, Error> {
        let mut tx = self.gateway_snapshot().await?;
        if grant.actor.as_deref().unwrap_or_default().is_empty()
            && !self.guests_allowed(&mut tx).await?
        {
            return Ok(Some(403));
        }
        match self
            .check_permissions_held(
                &mut tx,
                &grant.grain_id,
                Principal::Token(hash.to_owned()),
                Default::default(),
            )
            .await
        {
            Ok(true) => return Ok(None),
            Ok(false) | Err(Error::SharedLinkUnavailable) => (),
            Err(e) => return Err(e),
        }
        // Distinguish unavailable grains only on denial, in the same snapshot as the proof.
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id": &grant.grain_id})
            .projection(doc! {"trashed":1, "suspended":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("api_tokens.grain"))?;
        let Some(grain) = grain else {
            return Ok(Some(401));
        };
        if truth(grain.get("trashed")) || truth(grain.get("suspended")) {
            return Ok(Some(410));
        }
        Ok(Some(403))
    }

    pub(crate) async fn keepalive_api_token(
        &self,
        secret: &str,
        duration_ms: u32,
    ) -> Result<bool, Error> {
        let update = unused_deadline(doc! {"$add":["$$NOW", i64::from(duration_ms)]}.into());
        let result = self
            .db
            .collection::<Document>("apiTokens")
            .update_one(live_webkey(&token_hash(secret)), update)
            .await
            .map_err(storage_error("api_tokens.keepalive"))?;
        Ok(result.matched_count == 1)
    }
}
