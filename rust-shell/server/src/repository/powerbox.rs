//! Publish a saved app capability to exactly one Powerbox destination.
mod claim;
mod saved;
pub(crate) use saved::SavedDriver;
mod http;
mod http_choices;
pub(crate) use http::{HttpAuth, HttpGrant};
pub(crate) use http_choices::HttpChoice;
mod email;
pub(crate) use email::{EmailCapability, EmailVerifier};
mod email_choices;
pub(crate) use email_choices::{EmailChoices, EmailQuery};
mod matching;
pub(crate) use matching::{CandidateCursor, GrainMatches};
pub(crate) mod network;
mod services;
use crate::sandstorm_capnp::powerbox_capnp::powerbox_descriptor::MatchQuality as Quality;
pub(crate) use services::ServiceChoice;
mod navigation;
pub(crate) use navigation::{ViewOffer, ViewOfferLease};
mod pending;
mod provider;
pub(super) mod temporary;
mod view;
pub(crate) use view::OfferedView;
mod webkey;
use super::{
    presentation::{at, string, truth},
    sessions::Account,
    storage_error, token_hash, writes, Error, Repository,
};
use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    options::ReturnDocument,
    ClientSession,
};

fn visible_view_grants(account: &str) -> Document {
    doc! {
        "owner.user.accountId":account, "objectId":{"$exists":false},
        "frontendRef":{"$exists":false}, "trashed":{"$exists":false},
        "revoked":{"$ne":true}, "suspended":{"$ne":true},
    }
}

pub enum PowerboxDelivery<'a> {
    Offer,
    OfferView,
    SaveView(&'a str),
    Fulfill {
        requester: &'a str,
        descriptor: String,
    },
}

pub(crate) use claim::Claim;

impl Repository {
    pub(crate) async fn save_powerbox_grant(
        &self,
        template: Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        self.save_grant(
            template,
            owner,
            super::app_services::GrantSource::Powerbox,
            super::new_sturdy_ref()?,
        )
        .await
    }

    /// The saved capability starts with a unique temporary owner. If the RPC
    /// disconnects or publication fails, regular Powerbox token cleanup reaps it.
    pub async fn publish_powerbox(
        &self,
        session: &str,
        stage: &str,
        token: &str,
        requirement: Document,
        delivery: PowerboxDelivery<'_>,
    ) -> Result<(), Error> {
        let id = token_hash(token);
        writes::retry_aborted(|| {
            self.try_publish_powerbox(session, stage, token, &id, &requirement, &delivery)
        })
        .await
    }

    async fn try_publish_powerbox(
        &self,
        session: &str,
        stage: &str,
        token: &str,
        id: &str,
        requirement: &Document,
        delivery: &PowerboxDelivery<'_>,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("powerbox.session"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("powerbox.begin"))?;
        let authority = self.session_authority(&mut tx, session).await?;
        let tokens = self.db.collection::<Document>("apiTokens");
        let staged = tokens
            .find_one_and_update(
                doc! {"_id":id, "owner.clientPowerboxOffer.sessionId":stage,"created":{"$gt":temporary::cutoff()}},
                doc! {"$push":{"requirements":requirement}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.token"))?
            .ok_or(Error::Invalid("Powerbox token unavailable."))?;
        let mut filter = doc! {"_id":session,"rustShellLeaseExpires":{"$gt":DateTime::now().timestamp_millis()},
        "denied":{"$exists":false},"rustPowerboxClosing":{"$ne":true},"powerboxView.fulfill":{"$exists":false}};
        let (owner, view) = match delivery {
            PowerboxDelivery::Fulfill {
                requester,
                descriptor,
            } => {
                filter.insert("powerboxRequest.requestingSession", *requester);
                self.db.collection::<Document>(pending::COLLECTION)
                    .insert_one(doc! {"_id":id,"provider":session,"requester":*requester,"checkAt":authority.until})
                    .session(&mut tx).await.map_err(storage_error("powerbox.queue_result"))?;
                (
                    Some(doc! {"clientPowerboxRequest":{"sessionId":*requester}}),
                    doc! {"fulfill":{"token":token,"descriptor":descriptor}},
                )
            }
            PowerboxDelivery::SaveView(title) => {
                let account = authority.account.as_ref().ok_or(Error::Unauthorized)?;
                let (owner, view_id) = self
                    .save_offered_view(&mut tx, &staged, &account.user, title, true)
                    .await?;
                (owner, doc! {"offer":{"uiView":{"tokenId":view_id}}})
            }
            PowerboxDelivery::OfferView => (
                Some(doc! {"clientPowerboxOffer":{"sessionId":session}}),
                doc! {"offer":{"uiView":{"token":token}}},
            ),
            PowerboxDelivery::Offer => (
                Some(doc! {"clientPowerboxOffer":{"sessionId":session}}),
                doc! {"offer":{"token":token}},
            ),
        };
        if let Some(owner) = owner {
            tokens
                .update_one(doc! {"_id":id}, doc! {"$set":{"owner":owner}})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.transfer"))?;
        } else {
            tokens
                .delete_one(doc! {"_id":id})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.duplicate"))?;
        }
        let changed = self
            .db
            .collection::<Document>("sessions")
            .update_one(filter, doc! {"$set":{"powerboxView":view}})
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.publish"))?;
        if changed.matched_count != 1 {
            return Err(Error::GrainUnavailable);
        }
        writes::commit_once_more_if_unknown(&mut tx).await
    }

    async fn save_offered_view(
        &self,
        tx: &mut ClientSession,
        staged: &Document,
        user_doc: &Document,
        title: &str,
        allow_new_grant: bool,
    ) -> Result<(Option<Document>, String), Error> {
        // A descriptor is supplied by the app. Only an actual persistent UiView
        // grant can be promoted to an account-owned entry in the grain list.
        let invalid = || Error::Invalid("The offered capability is not a grain view.");
        let grain_id = staged.get_str("grainId").map_err(|_| invalid())?;
        let source = staged.get_str("accountId").map_err(|_| invalid())?;
        if ["objectId", "frontendRef", "hasApiHost"]
            .iter()
            .any(|key| staged.contains_key(*key))
        {
            return Err(invalid());
        }
        // Two sessions may offer the same view at once. Serialize identity
        // assignment and duplicate detection with the other native sharing writes.
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one_and_update(
                doc! {"_id":grain_id},
                doc! {"$inc":{"rustSharingRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        let account_id = user_doc
            .get_str("_id")
            .map_err(|_| Error::GrainUnavailable)?;
        let mut equivalent = doc! {"grainId":grain_id,"accountId":source,"owner.user.accountId":account_id,
        "objectId":{"$exists":false},"frontendRef":{"$exists":false},"revoked":{"$exists":false},"trashed":{"$exists":false},"suspended":{"$exists":false}};
        // Token fields can carry additional restrictions. Never substitute an
        // existing grant with different expiry, parent, or membrane requirements.
        for (key, value) in staged {
            if !matches!(key.as_str(), "_id" | "created" | "owner") {
                equivalent.insert(key, doc! {"$eq":value});
            }
        }
        let mut cursor = self
            .db
            .collection::<Document>("apiTokens")
            .find(equivalent)
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.views"))?;
        while let Some(other) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("powerbox.view"))?
        {
            if other.keys().all(|k| {
                matches!(k.as_str(), "_id" | "created" | "owner" | "lastUsed")
                    || staged.contains_key(k)
            }) {
                return Ok((None, string(&other, "_id")));
            }
        }
        // An equivalent recipient entry above needs no new grant.
        if !allow_new_grant {
            return Err(Error::Invalid(
                "The grain’s permissions have changed. Choose the person again.",
            ));
        }
        let owner = self.view_user_owner(tx, &grain, user_doc, title).await?;
        Ok((Some(owner), string(staged, "_id")))
    }

    async fn view_user_owner(
        &self,
        tx: &mut ClientSession,
        grain: &Document,
        user_doc: &Document,
        title: &str,
    ) -> Result<Document, Error> {
        let grain_id = grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
        let account_id = user_doc
            .get_str("_id")
            .map_err(|_| Error::GrainUnavailable)?;
        let identity = self
            .grain_identity(
                tx,
                grain_id,
                &string(grain, "userId"),
                grain.get_str("identityId").ok(),
                truth(grain.get("private")),
                user_doc,
            )
            .await?;
        let package_id = string(grain, "packageId");
        let mut metadata = doc! {"appTitle":{"defaultText":""}};
        for collection in ["packages", "devpackages"] {
            if let Some(pkg) = self
                .db
                .collection::<Document>(collection)
                .find_one(doc! {"_id":&package_id})
                .projection(doc! {"manifest.appTitle":1,"manifest.metadata.icons":1,"appId":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.package"))?
            {
                if let Some(title) = at(&pkg, "manifest.appTitle") {
                    metadata.insert("appTitle", title);
                }
                if let Some(icon) = at(&pkg, "manifest.metadata.icons.grain")
                    .or_else(|| at(&pkg, "manifest.metadata.icons.appGrid"))
                {
                    metadata.insert("icon", icon);
                } else {
                    metadata.insert("appId", string(&pkg, "appId"));
                }
                break;
            }
        }
        let mut user = doc! {"accountId":account_id,"identityId":identity,"title":title,"denormalizedGrainMetadata":metadata};
        if let Some(upstream) = grain
            .get("title")
            .and_then(Bson::as_str)
            .filter(|t| *t != title)
        {
            user.insert("upstreamTitle", upstream);
        }
        Ok(doc! {"user":user})
    }
}
