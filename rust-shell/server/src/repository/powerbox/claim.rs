//! Resolve a requester-sealed grant and capture the authority needed to restore it.
use super::*;
pub(crate) enum Claim {
    Supervisor {
        bytes: Vec<u8>,
        template: Document,
        provider: Option<crate::repository::GrainStart>,
    },
    Identity(crate::repository::IdentityGrant),
    EmailVerifier {
        template: Document,
        id: String,
        restricted: bool,
    },
    VerifiedEmail {
        template: Document,
    },
    View {
        template: Document,
    },
    Http(HttpGrant),
    Network {
        tls: bool,
        template: Document,
    },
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
                    let mut link = doc! {"id":row.get("parentToken").cloned()};
                    if let Some(key) = row.get("parentTokenKey") {
                        link.insert("key", key);
                    }
                    parents.push(link);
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
                let row = self
                    .db
                    .collection::<Document>("grains")
                    .find_one(
                        doc! {"_id":source,"trashed":{"$exists":false},"suspended":{"$ne":true}},
                    )
                    .projection(doc! {"appId":1,"packageId":1,"userId":1})
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("powerbox.provider_grain"))?
                    .ok_or(Error::GrainUnavailable)?;
                Some(self.grain_start(&mut tx, &row).await?)
            };
            let row = self
                .db
                .collection::<Document>("apiTokens")
                .find_one(doc! {"_id":root.get_str("_id").map_err(|_| Error::GrainUnavailable)?})
                .projection(doc! {"objectId.appRef":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.app_ref"))?
                .ok_or(Error::GrainUnavailable)?;
            let bytes = row
                .get_document("objectId")
                .ok()
                .and_then(|o| o.get_binary_generic("appRef").ok())
                .ok_or(Error::GrainUnavailable)?
                .to_vec();
            // App object IDs, like Identity roots, have no encrypted payload.
            leaf.remove("parentTokenKey");
            Claim::Supervisor {
                bytes,
                provider,
                template: leaf,
            }
        } else if let Some(value) = at(&root, "frontendRef.ipNetwork") {
            leaf.remove("parentTokenKey");
            Claim::Network {
                tls: network::uses_tls(value)?,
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
            let account = account.as_str().ok_or(Error::GrainUnavailable)?.to_owned();
            // The parent hash preserves the entire revocation chain. Identity roots
            // contain no encrypted payload, so saved copies need no parent secret.
            leaf.remove("parentTokenKey");
            Claim::Identity(crate::repository::IdentityGrant {
                account,
                template: leaf,
                source: crate::repository::app_services::GrantSource::Powerbox,
            })
        } else if let Some(verifier) = at(&root, "frontendRef.emailVerifier") {
            let verifier = verifier.as_document().ok_or(Error::GrainUnavailable)?;
            let id = verifier
                .get_str("id")
                .map_err(|_| Error::GrainUnavailable)?
                .to_owned();
            let restricted = match verifier.get("services") {
                None | Some(Bson::Null) => false,
                Some(Bson::Array(_)) => true,
                _ => return Err(Error::GrainUnavailable),
            };
            leaf.remove("parentTokenKey");
            Claim::EmailVerifier {
                template: leaf,
                id,
                restricted,
            }
        } else if at(&root, "frontendRef.verifiedEmail").is_some() {
            // The proof carries no encrypted fields. The parent hash preserves its provenance.
            leaf.remove("parentTokenKey");
            Claim::VerifiedEmail { template: leaf }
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
