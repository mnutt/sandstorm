//! Consume only the browser's pending UiView navigation on its existing lease.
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
}

impl ViewOfferLease<'_> {
    fn selector(self, lease: &str) -> Result<Document, Error> {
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
                    "_id":0,"rustShellLeaseExpires":1,"pending":{"$ne":[{"$type":"$powerboxView.offer.uiView"},"missing"]}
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
        q.insert("powerboxView.offer.uiView", doc! {"$exists":true});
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
        if let ViewOfferLease::Shared {
            webkey,
            login_key,
            mount:
                SharedMount {
                    domain: Some(domain),
                    origin,
                    cookie,
                },
            ..
        } = binding
        {
            if self
                .db
                .collection::<Document>("standaloneDomains")
                .find_one(doc! {"_id":domain,"token":webkey})
                .projection(doc! {"_id":1})
                .session(&mut tx)
                .await
                .map_err(err)?
                .is_none()
            {
                return Err(Error::SharedLinkUnavailable);
            }
            if let Some(key) = login_key {
                let attempt = self.db.collection::<Document>("rustShellStandaloneLogins").find_one(doc! {
                    "cookie":hash(cookie.ok_or(Error::Unauthorized)?),"origin":origin,"phase":"active","loginKey":key,"tokenHash":token_hash(webkey),"expires":{"$gt":DateTime::now()}
                }).projection(doc! {"expires":1}).session(&mut tx).await.map_err(err)?.ok_or(Error::Unauthorized)?;
                until = until.min(
                    attempt
                        .get_datetime("expires")
                        .map_err(|_| Error::Unauthorized)?
                        .timestamp_millis(),
                );
            }
        }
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
        let offer = before
            .get_document("powerboxView")
            .ok()
            .filter(|v| v.len() == 1)
            .and_then(|v| v.get_document("offer").ok())
            .filter(|v| v.len() == 1)
            .and_then(|v| v.get_document("uiView").ok())
            .filter(|o| o.len() == 1)
            .ok_or(Error::GrainUnavailable)?;
        let (id, owner) = if let Some(account) = &authority.account {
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
                doc! {"owner": {"clientPowerboxOffer":{"sessionId":lease}}},
            )
        };
        let mut select = doc! {"_id":&id,"objectId":{"$exists":false},"frontendRef":{"$exists":false},"hasApiHost":{"$exists":false},
        "accountId":{"$type":"string"}};
        select.extend(owner);
        let token = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(select)
            .session(&mut tx)
            .await
            .map_err(err)?
            .ok_or(Error::GrainUnavailable)?;
        if token
            .get_document("owner")
            .map_or(true, |owner| owner.len() != 1)
            || authority.account.as_ref().is_some_and(|a| {
                at(&token, "owner.user.accountId").and_then(Bson::as_str)
                    != Some(a.account_id.as_str())
            })
            || token.get_str("accountId").map_or(true, str::is_empty)
        {
            return Err(Error::GrainUnavailable);
        }
        // Both native and Meteor account-owned leaves carry owner.user; the
        // claimed-view validator proves the leaf's live ancestry and requirements.
        let (target, _) = Box::pin(self.check_claimed_view(&mut tx, &token)).await?;
        let grain = target
            .get_str("_id")
            .map_err(|_| Error::GrainUnavailable)?
            .to_owned();
        validate_id(&grain)?;
        let destination = if authority.account.is_some() {
            ViewOffer::Grain(grain)
        } else if let ViewOfferLease::Shared { webkey, .. } = binding {
            ViewOffer::Shared(
                self.accept_view_webkey(
                    &mut tx,
                    token,
                    offer
                        .get_str("token")
                        .map_err(|_| Error::GrainUnavailable)?,
                    webkey,
                )
                .await?,
            )
        } else {
            return Err(Error::Unauthorized);
        };
        if until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        writes::commit_once_more_if_unknown(&mut tx).await?;
        Ok(Some(destination))
    }

    async fn accept_view_webkey(
        &self,
        tx: &mut ClientSession,
        mut token: Document,
        staged: &str,
        source: &str,
    ) -> Result<String, Error> {
        let mut secret = match token.get("parentToken") {
            Some(Bson::String(parent)) => URL_SAFE_NO_PAD.encode(
                Sha256::new()
                    .chain_update(source.as_bytes())
                    .chain_update(parent.as_bytes())
                    .finalize(),
            ),
            None => new_sturdy_ref()?,
            _ => return Err(Error::GrainUnavailable),
        };
        if token.contains_key("parentTokenKey") {
            let link = http::parent_link(&token);
            http::root_secret(staged, &[link], Some(&mut token))?;
        }
        let tokens = self.db.collection::<Document>("apiTokens");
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
        if let Some(mut previous) = existing {
            let mut candidate = child;
            for key in ["created", "lastUsed"] {
                previous.remove(key);
                candidate.remove(key);
            }
            if previous != candidate {
                secret = new_sturdy_ref()?;
                tokens
                    .insert_one(accepted(&secret)?)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("powerbox.accept_view"))?;
            }
        }
        self.remove_tokens(doc! {"_id":token_hash(staged)}, tx)
            .await?;
        Ok(secret)
    }
}

#[cfg(test)]
mod tests;
