//! Consume the browser's pending Powerbox offer on its existing lease.
use super::*;
use crate::repository::{
    grain_management::validate_id, hash, new_sturdy_ref, shared_links::link_hash, SharedMount,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) enum ViewOfferLease<'a> {
    Account {
        login: &'a str,
    },
    Shared {
        scope: &'a str,
        webkey: &'a str,
        login_key: Option<&'a str>,
        mount: SharedMount<'a>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ViewOffer {
    Grain(String),
    Shared(String),
    Link(String),
}

impl ViewOfferLease<'_> {
    pub(in crate::repository) fn selector(self, lease: &str) -> Result<Document, Error> {
        let mut q = doc! {"_id":lease,"rustShellSession":true,"denied":{"$exists":false},"rustPowerboxClosing":{"$ne":true}};
        match self {
            Self::Account { login } => {
                let field = if lease.starts_with("ro-") {
                    "rustOwnerLogin"
                } else if lease.starts_with("rr-") {
                    "rustRecipientLogin"
                } else {
                    return Err(Error::GrainUnavailable);
                };
                q.extend(doc! {(field):hash(login),"hashedToken":{"$exists":false},"userId":{"$type":"string"},"identityId":{"$type":"string"}});
            }
            Self::Shared {
                scope,
                webkey,
                login_key,
                mount,
            } => {
                if !lease.starts_with("rs-")
                    || lease.starts_with("rs-standalone-") != mount.domain.is_some()
                {
                    return Err(Error::SharedLinkUnavailable);
                }
                q.extend(doc! {"hashedToken":link_hash(webkey)?,"rustSharedScope":scope,"parentOrigin":mount.origin});
                match login_key {
                    Some(key) => {
                        q.extend(doc! {"rustSharedLogin":key,"userId":{"$type":"string"},"identityId":{"$type":"string"}});
                        if mount.domain.is_some() {
                            q.insert("rustStandaloneLogin",hash(mount.cookie.ok_or(Error::Unauthorized)?));
                        }
                    }
                    None => q.extend(doc! {"rustSharedLogin":{"$exists":false},"userId":{"$exists":false},"identityId":{"$exists":false}}),
                }
            }
        }
        Ok(q)
    }
}

impl Repository {
    pub(crate) async fn wait_for_view_offer(
        &self,
        lease: &str,
        binding: ViewOfferLease<'_>,
    ) -> Result<ViewOffer, Error> {
        let mut query = binding.selector(lease)?;
        let watch = self.network_watch(Some(lease));
        let mut changes = watch.changes.subscribe();
        loop {
            if !changes.borrow_and_update().ready {
                return Err(Error::Unavailable);
            }
            query.insert(
                "rustShellLeaseExpires",
                doc! {"$gt":DateTime::now().timestamp_millis()},
            );
            // An idle waiter depends only on its session row. The full grant proof
            // runs inside consumption, before any destination leaves the repository.
            let row = watch.track(async {
                self.db.collection::<Document>("sessions").find_one(query.clone()).projection(doc! {
                    "_id":0,"rustShellLeaseExpires":1,"pending":{"$ne":[{"$type":"$powerboxView.offer"},"missing"]}
                }).await.map_err(storage_error("powerbox.wait_view"))?.ok_or(Error::GrainUnavailable)
            }).await?;
            if row.get_bool("pending").unwrap_or(false) {
                if let Some(offer) =
                    writes::retry_aborted(|| self.consume_view_offer(lease, binding, &query))
                        .await?
                {
                    return Ok(offer);
                }
                // A competing waiter consumed the offer; reread before sleeping.
                continue;
            }
            let until = super::super::presentation::millis(row.get("rustShellLeaseExpires"))
                .ok_or(Error::GrainUnavailable)?;
            let remaining = until
                .saturating_sub(DateTime::now().timestamp_millis())
                .max(0) as u64;
            tokio::select! {
                result = changes.changed() => result.map_err(|_| Error::Unavailable)?,
                _ = tokio::time::sleep(Duration::from_millis(remaining)) => {},
            }
        }
    }

    async fn consume_view_offer(
        &self,
        lease: &str,
        binding: ViewOfferLease<'_>,
        selector: &Document,
    ) -> Result<Option<ViewOffer>, Error> {
        let err = |e| storage_error("powerbox.navigate")(e);
        let mut tx = self.db.client().start_session().await.map_err(err)?;
        tx.start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .await
            .map_err(err)?;
        let mut q = selector.clone();
        q.insert("powerboxView.offer", doc! {"$exists":true});
        q.insert(
            "rustShellLeaseExpires",
            doc! {"$gt":DateTime::now().timestamp_millis()},
        );
        let Some(before) = self
            .db
            .collection::<Document>("sessions")
            .find_one_and_update(q, doc! {"$unset":{"powerboxView":1}})
            .projection(doc! {"powerboxView":1})
            .session(&mut tx)
            .await
            .map_err(err)?
        else {
            tx.abort_transaction().await.map_err(err)?;
            return Ok(None);
        };
        let authority = self.session_authority(&mut tx, lease).await?;
        let row = &authority.row;
        let mut until = authority.until;
        if !lease.starts_with("ro-") {
            Box::pin(
                self.effective_permissions(
                    &mut tx,
                    row.get_str("grainId")
                        .map_err(|_| Error::GrainUnavailable)?,
                    authority.principal,
                    0,
                    &mut until,
                ),
            )
            .await?;
        }
        if until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        let destination = self
            .view_destination(&mut tx, lease, binding, authority.account.as_ref(), &before)
            .await;
        if until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        // The source is still authorized. A rejected destination belongs to this
        // one offer, so reconnect should wait for the next one. Storage failures
        // leave the session and any staged grant intact for retry.
        match destination {
            Ok(_)
            | Err(Error::GrainUnavailable | Error::SharedLinkUnavailable | Error::Invalid(_)) => {
                writes::commit_once_more_if_unknown(&mut tx).await?;
            }
            _ => {}
        }
        destination.map(Some)
    }

    async fn view_destination(
        &self,
        tx: &mut ClientSession,
        lease: &str,
        binding: ViewOfferLease<'_>,
        account: Option<&Account>,
        before: &Document,
    ) -> Result<ViewOffer, Error> {
        let offer = before
            .get_document("powerboxView")
            .ok()
            .filter(|v| v.len() == 1)
            .and_then(|v| v.get_document("offer").ok())
            .filter(|v| v.len() == 1)
            .ok_or(Error::GrainUnavailable)?;
        if let Ok(staged) = offer.get_str("token") {
            return self.capability_link(tx, lease, binding, staged).await;
        }
        let offer = offer
            .get_document("uiView")
            .ok()
            .filter(|o| o.len() == 1)
            .ok_or(Error::GrainUnavailable)?;
        let (id, owner) = if let Some(account) = account {
            (
                offer
                    .get_str("tokenId")
                    .map_err(|_| Error::GrainUnavailable)?
                    .to_owned(),
                doc! {"owner.user.accountId":&account.account_id},
            )
        } else {
            (
                token_hash(
                    offer
                        .get_str("token")
                        .map_err(|_| Error::GrainUnavailable)?,
                ),
                doc! {"owner": {"clientPowerboxOffer":{"sessionId":lease}}, "created":{"$gt":temporary::cutoff()}},
            )
        };
        let mut select = doc! {"_id":&id,"objectId":{"$exists":false},"frontendRef":{"$exists":false},"hasApiHost":{"$exists":false},
        "accountId":{"$type":"string"}};
        select.extend(owner);
        let token = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(select)
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.navigate"))?
            .ok_or(Error::GrainUnavailable)?;
        if token
            .get_document("owner")
            .map_or(true, |owner| owner.len() != 1)
            || account.is_some_and(|a| {
                at(&token, "owner.user.accountId").and_then(Bson::as_str)
                    != Some(a.account_id.as_str())
            })
            || token.get_str("accountId").map_or(true, str::is_empty)
        {
            return Err(Error::GrainUnavailable);
        }
        // Both native and Meteor account-owned leaves carry owner.user; the
        // claimed-view validator proves the leaf's live ancestry and requirements.
        let (target, _) = Box::pin(self.check_claimed_view(tx, &token)).await?;
        let grain = target
            .get_str("_id")
            .map_err(|_| Error::GrainUnavailable)?
            .to_owned();
        validate_id(&grain)?;
        let destination = if account.is_some() {
            ViewOffer::Grain(grain)
        } else if let ViewOfferLease::Shared { webkey, .. } = binding {
            ViewOffer::Shared(
                self.accept_offer_webkey(
                    tx,
                    token,
                    offer
                        .get_str("token")
                        .map_err(|_| Error::GrainUnavailable)?,
                    Some(webkey),
                )
                .await?,
            )
        } else {
            return Err(Error::Unauthorized);
        };
        Ok(destination)
    }

    async fn capability_link(
        &self,
        tx: &mut ClientSession,
        lease: &str,
        binding: ViewOfferLease<'_>,
        staged: &str,
    ) -> Result<ViewOffer, Error> {
        let id = token_hash(staged);
        let token = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(
                doc! {"_id":&id, "owner":{"clientPowerboxOffer":{"sessionId":lease}},
                "created":{"$gt":temporary::cutoff()}, "hasApiHost":{"$exists":false}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.offer_link"))?
            .ok_or(Error::GrainUnavailable)?;
        // Validate the prospective bearer with the same proof used when a
        // requesting grain pastes the link. This does not redeem the link.
        let mut row = self.sharing_token(tx, &id).await?;
        row.insert("owner", doc! {"webkey":Bson::Null});
        if row.contains_key("accountId") {
            Box::pin(self.authorize_bearer_view(tx, &id, row, |_| {}))
                .await?
                .ok_or(Error::SharedLinkUnavailable)?;
        } else {
            Box::pin(self.authorize_object_webkey(tx, row, &mut Vec::new())).await?;
        }
        let source = match binding {
            ViewOfferLease::Account { .. } => None,
            ViewOfferLease::Shared { webkey, .. } => Some(webkey),
        };
        let secret = self.accept_offer_webkey(tx, token, staged, source).await?;
        let digest = hash(&format!("x{secret}"));
        let host = self
            .wildcard
            .replace('*', &format!("api-{}", &digest[..32]));
        Ok(ViewOffer::Link(format!(
            "{}://{host}/#{secret}",
            self.main_url.scheme()
        )))
    }

    async fn accept_offer_webkey(
        &self,
        tx: &mut ClientSession,
        mut token: Document,
        staged: &str,
        source: Option<&str>,
    ) -> Result<String, Error> {
        let mut secret = match (source, token.get("parentToken")) {
            (Some(source), Some(Bson::String(parent))) => URL_SAFE_NO_PAD.encode(
                Sha256::new()
                    .chain_update(source.as_bytes())
                    .chain_update(parent.as_bytes())
                    .finalize(),
            ),
            (_, None) | (None, Some(Bson::String(_))) => new_sturdy_ref()?,
            _ => return Err(Error::GrainUnavailable),
        };
        if token.contains_key("parentTokenKey") {
            let link = http::parent_link(&token);
            http::root_secret(staged, &[link], Some(&mut token))?;
        } else if let Some(http) = at(&token, "frontendRef.http").and_then(Bson::as_document) {
            token = HttpGrant::open(staged, &[], http.clone(), token)?.template;
        }
        let tokens = self.db.collection::<Document>("apiTokens");
        token.remove("rustCollectionVariant");
        token.insert("owner", doc! {"webkey":Bson::Null});
        let accepted = |secret: &str| -> Result<Document, Error> {
            let mut child = token.clone();
            child.insert("_id", token_hash(secret));
            http::seal_template(&mut child, secret)?;
            Ok(child)
        };
        let child = accepted(&secret)?;
        let existing = tokens
            .find_one_and_update(
                doc! {"_id":token_hash(&secret)},
                doc! {"$setOnInsert":&child},
            )
            .upsert(true)
            .session(&mut *tx)
            .await
            .map_err(super::super::error::upsert_error("powerbox.accept_view"))?;
        if existing.is_some_and(|previous| !equivalent(previous, child)) {
            // The legacy key already denotes different authority. Keep each variant
            // on its accepted token so normal grain/token deletion also removes it.
            let mut authority = token.clone();
            for key in ["_id", "created", "lastUsed"] {
                authority.remove(key);
            }
            let bytes = mongodb::bson::serialize_to_vec(&sorted(Bson::Document(authority)))
                .map_err(|_| Error::Unavailable)?;
            let source = source.ok_or(Error::Unavailable)?;
            let slot = variant_ref(source, b"authority", &bytes);
            let derive = |nonce: &str| variant_ref(source, b"webkey", nonce.as_bytes());
            let previous = tokens
                .find_one(doc! {"rustCollectionVariant.slot":&slot})
                .sort(doc! {"rustCollectionVariant.generation":-1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.find_variant"))?;
            let mut generation = 0i64;
            let mut found = false;
            if let Some(mut previous) = previous {
                let marker = previous
                    .remove("rustCollectionVariant")
                    .ok_or(Error::Unavailable)?;
                let marker = marker.as_document().ok_or(Error::Unavailable)?;
                generation = marker
                    .get_i64("generation")
                    .map_err(|_| Error::Unavailable)?
                    .checked_add(1)
                    .ok_or(Error::Unavailable)?;
                secret = derive(marker.get_str("nonce").map_err(|_| Error::Unavailable)?);
                found = equivalent(previous, accepted(&secret)?);
            }
            if !found {
                let nonce = new_sturdy_ref()?;
                secret = derive(&nonce);
                let mut child = accepted(&secret)?;
                child.insert(
                    "rustCollectionVariant",
                    doc! {"slot":slot,"generation":generation,"nonce":nonce},
                );
                // A concurrent publisher of this generation wins the unique index.
                // Retry its transaction to compare and reuse the winner.
                tokens
                    .insert_one(child)
                    .session(&mut *tx)
                    .await
                    .map_err(super::super::error::upsert_error("powerbox.insert_variant"))?;
            }
        }
        self.remove_tokens(doc! {"_id":token_hash(staged)}, tx)
            .await?;
        Ok(secret)
    }
}

fn variant_ref(source: &str, purpose: &[u8], input: &[u8]) -> String {
    // Domain-separate the private key from the public database ID (SHA256(source)).
    let private = Sha256::new()
        .chain_update(b"Sandstorm/Collections/v1\0")
        .chain_update(source.as_bytes())
        .finalize();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &private);
    let mut mac = ring::hmac::Context::with_key(&key);
    mac.update(purpose);
    mac.update(&[0]);
    mac.update(input);
    URL_SAFE_NO_PAD.encode(mac.sign().as_ref())
}

fn equivalent(mut previous: Document, mut candidate: Document) -> bool {
    for key in ["created", "lastUsed"] {
        previous.remove(key);
        candidate.remove(key);
    }
    previous == candidate
}

fn sorted(value: Bson) -> Bson {
    match value {
        Bson::Document(doc) => {
            let mut fields: Vec<_> = doc.into_iter().collect();
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            Bson::Document(
                fields
                    .into_iter()
                    .map(|(key, v)| (key, sorted(v)))
                    .collect(),
            )
        }
        Bson::Array(values) => Bson::Array(values.into_iter().map(sorted).collect()),
        value => value,
    }
}

#[cfg(test)]
mod tests;
