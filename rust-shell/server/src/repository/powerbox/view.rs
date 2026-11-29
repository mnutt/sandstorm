//! Direct UiView grants belong to the requesting app session until claimed.
use super::super::presentation::shared_title;
use super::*;
use crate::sandstorm_capnp::{grain_capnp::ui_view, powerbox_capnp::powerbox_descriptor};
use base64::{engine::general_purpose::URL_SAFE, Engine};
use capnp::traits::HasTypeId;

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

    pub(crate) async fn issue_powerbox_view(
        &self,
        login: &str,
        chain: &[String],
        target: &str,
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
                        doc! {"_id":target,"trashed":{"$exists":false},"suspended":{"$ne":true}},
                        doc! {"$inc":{"rustSharingRevision":1}},
                    )
                    .projection(doc! {"title":1,"userId":1,"cachedViewInfo.roles":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("powerbox.view_grain"))?
                    .ok_or(Error::GrainUnavailable)?;
                let title = if grain.get_str("userId").ok() == Some(&account.account_id) {
                    string(&grain, "title")
                } else {
                    Box::pin(self.require_account_grain_access(tx, target, &account.account_id))
                        .await?;
                    let mut filter = visible_view_grants(&account.account_id);
                    filter.insert("grainId", target);
                    let saved = self
                        .db
                        .collection::<Document>("apiTokens")
                        .find_one(filter)
                        .sort(doc! {"created":1,"_id":1})
                        .projection(doc! {"owner.user":1})
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("powerbox.view_title"))?
                        .ok_or(Error::GrainUnavailable)?;
                    shared_title(
                        at(&saved, "owner.user")
                            .and_then(Bson::as_document)
                            .ok_or(Error::GrainUnavailable)?,
                    )
                };
                let descriptor = descriptor(&title)?;
                self.db.collection::<Document>("apiTokens").insert_one(doc! {
                    "_id":token_hash(token),"grainId":target,"accountId":&account.account_id,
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
