//! Direct UiView grants belong to the requesting app session until claimed.
use super::*;
use crate::sandstorm_capnp::{grain_capnp::ui_view, powerbox_capnp::powerbox_descriptor};
use base64::{engine::general_purpose::URL_SAFE, Engine};
use capnp::traits::HasTypeId;
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub(crate) struct OfferedView {
    pub target: String,
    pub title: String,
    pub revision: [u8; 32],
}

fn descriptor(title: &str) -> Result<String, Error> {
    let mut message = capnp::message::Builder::new_default();
    let mut tag = message
        .init_root::<powerbox_descriptor::Builder>()
        .init_tags(1)
        .get(0);
    tag.set_id(ui_view::Client::TYPE_ID);
    tag.init_value()
        .init_as::<ui_view::powerbox_tag::Builder>()
        .set_title(title);
    let mut bytes = Vec::new();
    capnp::serialize_packed::write_message(&mut bytes, &message).map_err(|_| Error::Unavailable)?;
    Ok(URL_SAFE.encode(bytes))
}

fn assignment(grain: &Document, key: &str) -> Result<Document, Error> {
    if key == "all" {
        return Ok(doc! {"allAccess":Bson::Null});
    }
    let index = key
        .parse::<u32>()
        .ok()
        .filter(|i| i.to_string() == key)
        .ok_or(Error::Invalid("Unknown permission role."))?;
    at(grain, "cachedViewInfo.roles")
        .and_then(Bson::as_array)
        .and_then(|roles| roles.get(index as usize))
        .and_then(Bson::as_document)
        .filter(|role| !truth(role.get("obsolete")))
        .ok_or(Error::Invalid("Unknown permission role."))?;
    Ok(doc! {"roleId":i64::from(index)})
}

impl Repository {
    pub(super) async fn powerbox_request_owner(
        &self,
        tx: &mut ClientSession,
        login: &str,
        chain: &[String],
        account: &str,
    ) -> Result<Document, Error> {
        let (session, ancestors) = chain.split_last().ok_or(Error::GrainUnavailable)?;
        for lease in ancestors {
            Box::pin(self.lock_sharing_grain(tx, login, lease, account)).await?;
        }
        let grain = Box::pin(self.lock_sharing_grain(tx, login, session, account)).await?;
        Ok(
            doc! {"clientPowerboxRequest":{"grainId":grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?,"sessionId":session}},
        )
    }

    pub(crate) fn powerbox_view_revision(grain: &Document) -> Result<[u8; 32], Error> {
        let mut definition = Document::new();
        for key in [
            "packageId",
            "packageSalt",
            "rustUpgradeGeneration",
            "cachedViewInfo.permissions",
            "cachedViewInfo.roles",
        ] {
            if let Some(value) = at(grain, key) {
                definition.insert(key, value.clone());
            }
        }
        let bytes = mongodb::bson::serialize_to_vec(&definition).map_err(|_| Error::Unavailable)?;
        Ok(Sha256::digest(bytes).into())
    }

    pub(crate) async fn issue_powerbox_view(
        &self,
        login: &str,
        chain: &[String],
        offered: &OfferedView,
        role: &str,
        token: &str,
    ) -> Result<String, Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let owner = self
                    .powerbox_request_owner(tx, login, chain, &account.account_id)
                    .await?;
                let grain = self
                    .db
                    .collection::<Document>("grains")
                    .find_one_and_update(
                        doc! {"_id":&offered.target,"trashed":{"$exists":false},"suspended":{"$ne":true},"rustPendingUpgrade":{"$exists":false}},
                        doc! {"$inc":{"rustSharingRevision":1}},
                    )
                    .projection(doc! {"title":1,"userId":1,"packageId":1,"packageSalt":1,"rustUpgradeGeneration":1,"cachedViewInfo.roles":1,"cachedViewInfo.permissions":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("powerbox.view_grain"))?
                    .ok_or(Error::GrainUnavailable)?;
                if Self::powerbox_view_revision(&grain)? != offered.revision {
                    return Err(Error::Invalid("The grain’s permissions have changed. Choose the grain again."));
                }
                let title = if grain.get_str("userId").ok() == Some(&account.account_id) {
                    super::super::presentation::clipped(&string(&grain,"title"), 256, "Untitled grain")
                } else {
                    self.account_grain_display(tx, &account.account_id, &grain).await?.0
                };
                if title != offered.title {
                    return Err(Error::Invalid("The grain’s title has changed. Choose the grain again."));
                }
                let descriptor = descriptor(&title)?;
                self.db.collection::<Document>("apiTokens").insert_one(doc! {
                    "_id":token_hash(token),"grainId":&offered.target,"accountId":&account.account_id,
                    "roleAssignment":assignment(&grain, role)?,"petname":"selected via Powerbox",
                    "created":DateTime::now(),"expires":Bson::Null,
                    "owner":owner,
                }).session(&mut *tx).await.map_err(storage_error("powerbox.create_view"))?;
                Ok(descriptor)
            }
            .await;
            write.finish(outcome).await
        })
        .await
    }

    pub(crate) async fn discard_powerbox_grant(
        &self,
        session: &str,
        token: &str,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("apiTokens")
            .delete_one(doc! {
                "_id":token_hash(token),"owner.clientPowerboxRequest.sessionId":session
            })
            .await
            .map_err(storage_error("powerbox.discard_view"))?;
        Ok(())
    }
}

impl Repository {
    pub(super) async fn check_claimed_view(
        &self,
        tx: &mut ClientSession,
        template: &Document,
    ) -> Result<(Document, Option<Vec<Bson>>), Error> {
        // The requester leaf is disposable after claim. Validate the captured leaf
        // and its live ancestors as a token vertex on every subsequent operation.
        let mut leaf = template.clone();
        leaf.insert("objectType", "missing");
        leaf.insert("owner", doc! {"frontend":Bson::Null});
        if !leaf.contains_key("accountId") {
            let target = template
                .get_str("grainId")
                .map_err(|_| Error::GrainUnavailable)?;
            leaf.insert("_id", "");
            let mut assignments = Vec::new();
            let mut consistent = true;
            let mut collect = |row: &Document| {
                consistent &= row
                    .get("grainId")
                    .is_none_or(|id| id.as_str() == Some(target));
                assignments.extend(row.get("roleAssignment").cloned());
            };
            let root = self
                .authorized_capability_root(tx, leaf, &mut Vec::new(), &mut collect)
                .await?
                .filter(|r| {
                    r.get_str("grainId").ok() == Some(target)
                        && r.get_str("objectType").ok() == Some("missing")
                        && !r.contains_key("frontendRef")
                })
                .ok_or(Error::GrainUnavailable)?;
            collect(&root);
            if !consistent {
                return Err(Error::GrainUnavailable);
            }
            let grain = self
                .db
                .collection::<Document>("grains")
                .find_one(doc! {"_id":&offered.target,"trashed":{"$exists":false},"suspended":{"$ne":true}})
                .projection(doc! {"packageId":1,"userId":1,"title":1,"private":1,"identityId":1})
                .session(tx)
                .await
                .map_err(storage_error("powerbox.raw_view"))?
                .ok_or(Error::GrainUnavailable)?;
            return Ok((grain, Some(assignments)));
        }
        Box::pin(self.authorized_view_chain(tx, "", leaf, |_| {}))
            .await?
            .map(|(grain, _, _)| (grain, None))
            .ok_or(Error::GrainUnavailable)
    }

    pub(crate) async fn claimed_view_info(
        &self,
        template: &Document,
    ) -> Result<(Document, String), Error> {
        let mut tx = self.gateway_snapshot().await?;
        let (target, assignments) = self.check_claimed_view(&mut tx, template).await?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":target.get("_id")})
            .projection(doc! {"appId":1,"cachedViewInfo":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.view_info"))?
            .ok_or(Error::GrainUnavailable)?;
        let mut info = grain
            .get_document("cachedViewInfo")
            .cloned()
            .unwrap_or_default();
        let width = info.get_array("permissions").map_or(0, Vec::len);
        if width > 0 {
            use super::super::shared_links::{granted_bits, Principal};
            let roles = info
                .get_array("roles")
                .map(Vec::as_slice)
                .unwrap_or_default();
            let allowed = if let Some(assignments) = assignments {
                let mut bits = (0..width).collect();
                for assignment in &assignments {
                    bits = granted_bits(Some(assignment), roles, &bits)
                        .ok_or(Error::GrainUnavailable)?;
                }
                bits
            } else {
                let source = if let Ok(parent) = template.get_str("parentToken") {
                    Principal::Token(parent.into())
                } else {
                    Principal::Account(
                        template
                            .get_str("accountId")
                            .map_err(|_| Error::GrainUnavailable)?
                            .into(),
                    )
                };
                let mut until = i64::MAX;
                let inherited = self
                    .effective_permissions(
                        &mut tx,
                        target.get_str("_id").map_err(|_| Error::GrainUnavailable)?,
                        source,
                        width,
                        &mut until,
                    )
                    .await?;
                let bits = inherited
                    .iter()
                    .enumerate()
                    .filter_map(|(i, bit)| bit.then_some(i))
                    .collect();
                granted_bits(template.get("roleAssignment"), roles, &bits)
                    .ok_or(Error::GrainUnavailable)?
            };
            let cached = info.get_array("deniedPermissions").ok();
            let denied: Vec<bool> = (0..width)
                .map(|i| {
                    !allowed.contains(&i)
                        || cached.and_then(|v| v.get(i)).and_then(Bson::as_bool) == Some(true)
                })
                .collect();
            info.insert("deniedPermissions", denied);
        }
        let mut package = Document::new();
        for (collection, filter) in [
            ("packages", doc! {"_id":target.get("packageId")}),
            ("devpackages", doc! {"appId":grain.get("appId")}),
        ] {
            if let Some(row) = self
                .db
                .collection::<Document>(collection)
                .find_one(filter)
                .projection(doc! {"manifest.appTitle":1,"manifest.metadata.icons.grain.assetId":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.view_package"))?
            {
                package = row;
                break;
            }
        }
        if !info.contains_key("appTitle") {
            if let Some(title) = at(&package, "manifest.appTitle") {
                info.insert("appTitle", title);
            }
        }
        info.remove("grainIcon");
        let icon =
            match at(&package, "manifest.metadata.icons.grain.assetId").and_then(Bson::as_str) {
                Some(asset) => format!(
                    "{}/{}",
                    self.static_prefix,
                    super::super::presentation::encode(asset)
                ),
                None => format!(
                    "{}/identicon/{}?s=24",
                    self.static_prefix,
                    super::super::presentation::app_icon_hash(&string(&grain, "appId"))
                ),
            };
        Ok((info, icon))
    }

    pub(crate) async fn save_claimed_view(
        &self,
        template: &Document,
        seal: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        let capnp::dynamic_value::Reader::Struct(value) = seal.into() else {
            unreachable!()
        };
        let owner = super::super::package_manifest::structure(value)
            .map_err(|_| Error::Invalid("Invalid capability owner."))?;
        if owner.len() != 1 || (owner.contains_key("user") && !template.contains_key("accountId")) {
            return Err(Error::Invalid("Invalid capability owner."));
        }
        let secret = super::super::new_sturdy_ref()?;
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("powerbox.save_view"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("powerbox.save_view_begin"))?;
            let (grain, _) = self.check_claimed_view(&mut tx, template).await?;
            let owner = if let Ok(user) = owner.get_document("user") {
                // Serialize identity assignment with other user-owned sharing writes.
                self.db
                    .collection::<Document>("grains")
                    .update_one(
                        doc! {"_id":grain.get("_id")},
                        doc! {"$inc":{"rustSharingRevision":1}},
                    )
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("powerbox.view_owner_lock"))?;
                let account = user
                    .get_str("accountId")
                    .map_err(|_| Error::GrainUnavailable)?;
                let user_doc = self
                    .db
                    .collection::<Document>("users")
                    .find_one(doc! {"_id":account})
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("powerbox.view_owner"))?
                    .ok_or(Error::GrainUnavailable)?;
                self.view_user_owner(&mut tx, &grain, &user_doc, &string(user, "title"))
                    .await?
            } else {
                owner.clone()
            };
            let mut token = template.clone();
            token.extend(doc! {"_id":token_hash(&secret),"created":DateTime::now(),"owner":owner});
            self.db
                .collection::<Document>("apiTokens")
                .insert_one(token)
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.save_view_insert"))?;
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await?;
        Ok(secret)
    }
}
