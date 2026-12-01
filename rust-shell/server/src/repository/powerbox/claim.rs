//! Resolve a requester-sealed grant and capture the authority needed to restore it.
use super::*;
pub(crate) enum Claim {
    Supervisor {
        bytes: Vec<u8>,
        template: Document,
        provider: Option<crate::repository::GrainStart>,
    },
    Identity(crate::repository::IdentityGrant),
    Email(EmailCapability, Document),
    View {
        template: Document,
    },
    Http(HttpGrant),
    Network {
        kind: network::NetworkChoice,
        template: Document,
    },
    NotificationHandle(Document),
    Platform {
        snapshot: Vec<u8>,
    },
}

impl Repository {
    pub(crate) async fn claim_powerbox(
        &self,
        session: &str,
        grain: &str,
        secret: &str,
        requirement: &Document,
    ) -> Result<Claim, Error> {
        let hash = token_hash(secret);
        writes::retry_aborted(|| self.try_claim(session, grain, &hash, secret, requirement)).await
    }

    async fn try_claim(
        &self,
        session: &str,
        grain: &str,
        hash: &str,
        secret: &str,
        requirement: &Document,
    ) -> Result<Claim, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("powerbox.claim_session"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("powerbox.claim_begin"))?;
        let row = self.sharing_token(&mut tx, hash).await?;
        let seal = row
            .get_document("owner")
            .ok()
            .filter(|owner| owner.len() == 1)
            .and_then(|owner| owner.get_document("clientPowerboxRequest").ok())
            .ok_or(Error::GrainUnavailable)?;
        if seal.get_str("sessionId").ok() != Some(session)
            || seal
                .get("grainId")
                .is_some_and(|id| id.as_str() != Some(grain))
        {
            return Err(Error::GrainUnavailable);
        }
        let mut first_uses = Vec::new();
        let mut parents = Vec::new();
        let view = row.contains_key("accountId");
        let root = if view {
            let (_, target, _) =
                Box::pin(self.authorized_view_chain(&mut tx, hash, row, |id| {
                    first_uses.push(id.to_owned())
                }))
                .await?
                .ok_or(Error::GrainUnavailable)?;
            doc! {"grainId":target}
        } else {
            Box::pin(
                self.authorized_object_root(&mut tx, row, &mut first_uses, |row| {
                    parents.push(http::parent_link(row));
                }),
            )
            .await?
            .ok_or(Error::GrainUnavailable)?
        };
        let mut leaf = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(doc! {"_id":&hash})
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.claim_template"))?
            .ok_or(Error::GrainUnavailable)?;
        for field in ["_id", "owner", "created", "expiresIfUnused"] {
            leaf.remove(field);
        }
        if !leaf.contains_key("requirements") {
            leaf.insert("requirements", Bson::Array(vec![]));
        }
        let requirements = leaf
            .get_array_mut("requirements")
            .map_err(|_| Error::GrainUnavailable)?;
        requirements.push(requirement.clone().into());
        let claim = if view {
            leaf.remove("parentTokenKey");
            Claim::View { template: leaf }
        } else if root.get_str("appRefType").ok() == Some("binData") {
            let source = root
                .get_str("grainId")
                .map_err(|_| Error::GrainUnavailable)?;
            let provider = if source == grain {
                None
            } else {
                Some(self.object_provider(&mut tx, source).await?)
            };
            let bytes = self.app_reference(&mut tx, &root).await?;
            // App object IDs, like Identity roots, have no encrypted payload.
            leaf.remove("parentTokenKey");
            Claim::Supervisor {
                bytes,
                provider,
                template: leaf,
            }
        } else if let Some(kind) = network::from_root(&root)? {
            leaf.remove("parentTokenKey");
            Claim::Network {
                kind,
                template: leaf,
            }
        } else if let Some(http) = at(&root, "frontendRef.http") {
            Claim::Http(HttpGrant::open(
                secret,
                &parents,
                http.as_document().ok_or(Error::GrainUnavailable)?.clone(),
                leaf,
            )?)
        } else if let Some(account) = at(&root, "frontendRef.identity") {
            leaf.remove("parentTokenKey");
            Claim::Identity(crate::repository::IdentityGrant::from_reference(
                account, leaf,
            )?)
        } else if let Some(kind) = EmailCapability::from_root(&root)? {
            leaf.remove("parentTokenKey");
            Claim::Email(kind, leaf)
        } else if at(&root, "frontendRef.notificationHandle").is_some() && !parents.is_empty() {
            // A parent-backed handle is already saved. Releasing its live client leaves
            // the notice alone. Direct handles still need the legacy unsaved-close behavior.
            root.get_document("frontendRef")
                .ok()
                .and_then(|r| r.get_str("notificationHandle").ok())
                .filter(|id| !id.is_empty())
                .ok_or(Error::GrainUnavailable)?;
            http::root_secret(secret, &parents, None)?;
            leaf.remove("parentTokenKey");
            Claim::NotificationHandle(leaf)
        } else {
            let reference = root
                .get_document("frontendRef")
                .map_err(|_| Error::GrainUnavailable)?;
            let target = doc! {"frontendRef":reference};
            let snapshot = mongodb::bson::serialize_to_vec(
                &doc! {"template":leaf,"target":target,"parents":parents},
            )
            .map_err(|_| Error::Unavailable)?;
            Claim::Platform { snapshot }
        };
        self.consume_powerbox_first_uses(&mut tx, first_uses)
            .await?;
        writes::commit_once_more_if_unknown(&mut tx).await?;
        Ok(claim)
    }
}
