//! Admission and renewal of HTTP API webkeys.
use super::{
    presentation::truth, shared_links::Principal, storage_error, token_hash, Error, Repository,
};
use mongodb::bson::{doc, Bson, DateTime, Document};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiSessionGrant {
    pub grain_id: String,
    pub actor: Option<String>,
    pub expires: Option<DateTime>,
}

#[derive(Debug)]
pub(crate) enum ApiOpenError {
    Denied(u16),
    Repository(Error),
}
impl From<Error> for ApiOpenError {
    fn from(e: Error) -> Self {
        match e {
            Error::SharedLinkUnavailable
            | Error::GuestAccessDisabled
            | Error::GrainUnavailable
            | Error::Unauthorized => Self::Denied(403),
            other => Self::Repository(other),
        }
    }
}

impl ApiSessionGrant {
    pub(super) fn deadline(&self) -> i64 {
        self.expires
            .map_or(i64::MAX, |date| date.timestamp_millis())
    }

    fn fields() -> Document {
        doc! {"_id":0,"grainId":1,"expires":1,"actor":{"$cond":["$forSharing", Bson::Null, "$accountId"]}}
    }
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
    pub(super) async fn api_session_grant(
        &self,
        tx: &mut mongodb::ClientSession,
        hash: &str,
    ) -> Result<Option<ApiSessionGrant>, Error> {
        super::observation::network_read("apiTokens", hash);
        self.db
            .collection::<ApiSessionGrant>("apiTokens")
            .find_one(live_webkey(hash))
            .projection(ApiSessionGrant::fields())
            .session(tx)
            .await
            .map_err(storage_error("api_tokens.authority"))
    }

    pub(super) async fn api_authority(
        &self,
        tx: &mut mongodb::ClientSession,
        hash: &str,
    ) -> Result<(ApiSessionGrant, Document, Option<Document>), Error> {
        let grant = self
            .api_session_grant(tx, hash)
            .await?
            .ok_or(Error::GrainUnavailable)?;
        let user = self.api_user(tx, grant.actor.as_deref()).await?;
        super::observation::network_read("grains", &grant.grain_id);
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(
                doc! {"_id":&grant.grain_id,"trashed":{"$exists":false},"suspended":{"$ne":true}},
            )
            .projection(doc! {"userId":1,"appId":1,"packageId":1,"packageSalt":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1,"cachedViewInfo.permissions":1,"cachedViewInfo.roles":1})
            .session(tx)
            .await
            .map_err(storage_error("api_tokens.target"))?
            .ok_or(Error::GrainUnavailable)?;
        Ok((grant, grain, user))
    }

    async fn api_user(
        &self,
        tx: &mut mongodb::ClientSession,
        actor: Option<&str>,
    ) -> Result<Option<Document>, Error> {
        Ok(if let Some(actor) = actor {
            super::observation::network_read("users", actor);
            Some(
                self.db
                    .collection::<Document>("users")
                    .find_one(doc! {"_id":actor,"suspended":{"$exists":false}})
                    .projection(doc! {"profile":1,"loginCredentials":1,"nonloginCredentials":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("api_tokens.actor"))?
                    .ok_or(Error::GrainUnavailable)?,
            )
        } else {
            if !self.guests_allowed(tx).await? {
                return Err(Error::GuestAccessDisabled);
            }
            None
        })
    }

    #[cfg(test)]
    pub(crate) async fn api_launch(&self, hash: &str) -> Result<super::AppLaunch, ApiOpenError> {
        Ok(self.api_launch_with_deadline(hash).await?.0)
    }

    pub(super) async fn api_launch_with_deadline(
        &self,
        hash: &str,
    ) -> Result<(super::AppLaunch, i64), ApiOpenError> {
        self.with_resume_quota(|| self.api_launch_with_deadline_once(hash))
            .await
    }

    async fn api_launch_with_deadline_once(
        &self,
        hash: &str,
    ) -> Result<(super::AppLaunch, i64), ApiOpenError> {
        let mut tx = self.gateway_snapshot().await?;
        let grant = self
            .api_session_grant(&mut tx, hash)
            .await?
            .ok_or(ApiOpenError::Denied(403))?;
        let user = self.api_user(&mut tx, grant.actor.as_deref()).await?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":&grant.grain_id})
            .projection(doc! {"userId":1,"appId":1,"packageId":1,"packageSalt":1,"identityId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1,"private":1,"suspended":1,"trashed":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("api_tokens.target"))?
            .ok_or(ApiOpenError::Denied(401))?;
        if truth(grain.get("trashed")) || truth(grain.get("suspended")) {
            return Err(ApiOpenError::Denied(410));
        }
        let principal = Principal::Token(hash.to_owned());
        let mut opening_deadline = grant.deadline();
        self.effective_permissions(
            &mut tx,
            &grant.grain_id,
            principal.clone(),
            0,
            &mut opening_deadline,
        )
        .await?;
        let (start, view_generation) = self.grain_start_for_view(&mut tx, &grain).await?;
        let identity = if let Some(user) = &user {
            let id = self
                .grain_identity(
                    &mut tx,
                    &start.grain,
                    &start.owner,
                    grain.get_str("identityId").ok(),
                    truth(grain.get("private")),
                    user,
                )
                .await?;
            Some(super::grain_sessions::unhex(&id, 32)?)
        } else {
            None
        };
        let profile = user.map(|user| crate::read_model::Profile {
            picture_url: self.canonical_picture(&user, 256),
            ..self.profile_projection(&user)
        });
        let expires = grant.deadline();
        let launch = super::AppLaunch {
            start,
            view_generation,
            request: None,
            principal,
            account: grant.actor,
            identity,
            profile,
            expires,
            parent: None,
            tab: Sha256::digest(format!("tab:{hash}"))[..16].to_vec(),
        };
        Ok((launch, opening_deadline))
    }

    pub(crate) async fn api_last_active(&self, launch: &super::AppLaunch) {
        self.record_session_activity(
            &launch.start.grain,
            launch.account.as_deref(),
            DateTime::now(),
        )
        .await;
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

#[cfg(test)]
mod first_use_tests;
