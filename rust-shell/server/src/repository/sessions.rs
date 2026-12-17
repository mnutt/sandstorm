use super::error::storage_error;
use super::presentation::{at, clipped, millis, string};
use super::*;
use mongodb::ClientSession;

// Meteor accounts-base dates resume-token expiry from the original sign-in.
pub(crate) const LOGIN_LIFETIME_SECONDS: u32 = 90 * 24 * 60 * 60;
pub(super) const RESUME_LIFETIME_MS: i64 = LOGIN_LIFETIME_SECONDS as i64 * 1000;

pub(super) struct Account {
    pub account_id: String,
    pub name: String,
    pub picture: String,
    pub expires: i64,
    login_issued_at: mongodb::bson::DateTime,
    pub user: Document,
}
pub(super) fn session_key(token: &str) -> Result<String, Error> {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(denied());
    }
    Ok(hash(token))
}

impl Repository {
    pub(super) async fn snapshot_account(
        &self,
        tx: &mut ClientSession,
        key: &str,
    ) -> Result<Account, Error> {
        super::observation::network_read("rustShellLinkedSessions", key);
        let link = self
            .db
            .collection::<Document>("rustShellLinkedSessions")
            .find_one(doc! {"_id":key})
            .projection(doc! {"accountId":1,"loginHash":1,"expires":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sessions.snapshot_link"))?
            .ok_or_else(denied)?;
        let owner = link.get_str("accountId").map_err(|_| denied())?;
        let login = link.get_str("loginHash").map_err(|_| denied())?;
        super::observation::network_read("users", owner);
        let user_filter = doc! {
            "_id":owner, "suspended":{"$exists":false},
            "loginCredentials":{"$exists":true}, "services.resume.loginTokens.hashedToken":login,
        };
        let user = self
            .db
            .collection::<Document>("users")
            .find_one(user_filter)
            .session(&mut *tx)
            .await
            .map_err(storage_error("sessions.snapshot_user"))?
            .ok_or_else(denied)?;
        self.account_from_documents(&link, user)
    }

    pub(super) async fn authorize(&self, token: &str) -> Result<Account, Error> {
        self.authorize_key(&session_key(token)?).await
    }
    pub(super) async fn authorize_key(&self, key: &str) -> Result<Account, Error> {
        let linked = self
            .find("rustShellLinkedSessions", doc! {"_id":key})
            .await?
            .ok_or_else(denied)?;
        let now = mongodb::bson::DateTime::now().timestamp_millis();
        let expires = millis(at(&linked, "expires")).ok_or_else(denied)?;
        if expires <= now {
            return Err(denied());
        }
        let account_id = string(&linked, "accountId");
        let login_hash = string(&linked, "loginHash");
        let user = self.find("users",doc!{"_id":&account_id,"suspended":{"$exists":false},
            "services.resume.loginTokens.hashedToken":&login_hash,"loginCredentials":{"$exists":true}}).await?.ok_or_else(denied)?;
        self.account_from_documents(&linked, user)
    }

    pub(super) fn account_from_documents(
        &self,
        linked: &Document,
        user: Document,
    ) -> Result<Account, Error> {
        let now = mongodb::bson::DateTime::now().timestamp_millis();
        let account_id = string(linked, "accountId");
        let login_hash = string(linked, "loginHash");
        let expires = millis(at(linked, "expires")).ok_or_else(denied)?;
        if at(&user, "loginCredentials")
            .and_then(|v| v.as_array())
            .is_none()
        {
            return Err(denied());
        }
        let login = at(&user, "services.resume.loginTokens")
            .and_then(|v| v.as_array())
            .and_then(|tokens| {
                tokens
                    .iter()
                    .filter_map(|v| v.as_document())
                    .find(|t| string(t, "hashedToken") == login_hash)
            })
            .ok_or_else(denied)?;
        // Sandstorm does not override Meteor's 90-day login lifetime. The linked
        // session can expire earlier, for example when limited by its provider.
        let issued = millis(at(login, "when")).ok_or_else(denied)?;
        let login_expires = issued.saturating_add(RESUME_LIFETIME_MS);
        let expires = expires
            .min(login_expires)
            .min(millis(at(&user, "expires")).unwrap_or(i64::MAX));
        if expires <= now {
            return Err(denied());
        }
        Ok(Account {
            account_id,
            login_issued_at: mongodb::bson::DateTime::from_millis(issued),
            name: clipped(&string(&user, "profile.name"), 160, "Sandstorm account"),
            picture: self.picture(&user),
            expires,
            user,
        })
    }

    /// Redeem Meteor's short-lived grant without extending the source login.
    pub async fn exchange_login_grant(
        &self,
        code: &str,
        state: &str,
        previous: Option<&str>,
    ) -> Result<String, Error> {
        use mongodb::bson::DateTime;
        // Consume before validation. A rejected or interrupted exchange always
        // requires a fresh confirmation from the main shell.
        let grant = self
            .db
            .collection::<Document>("rustShellLoginGrants")
            .find_one_and_delete(doc! {"_id":hash(code)})
            .await
            .map_err(storage_error("handoff.consume"))?
            .ok_or_else(denied)?;
        let deadline = *grant.get_datetime("expires").map_err(|_| denied())?;
        if grant.get_str("state").ok() != Some(state) {
            return Err(denied());
        }
        let account = grant.get_str("accountId").map_err(|_| denied())?;
        let login = grant.get_str("loginHash").map_err(|_| denied())?;
        let token = super::login::secret()?;
        super::writes::retry_aborted(|| async {
            if deadline <= DateTime::now() {
                return Err(denied());
            }
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("handoff.begin"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("handoff.begin"))?;
        // Serialize publication with suspension and source-token revocation.
        let user = self.db.collection::<Document>("users").find_one_and_update(
            doc! {"_id":account,"suspended":{"$exists":false},"loginCredentials":{"$exists":true},"services.resume.loginTokens.hashedToken":login},
            doc! {"$inc":{"rustShellWriteRevision":1}}).session(&mut tx).await
            .map_err(storage_error("handoff.authorize"))?.ok_or_else(denied)?;
        let mut linked = doc! {"_id":hash(&token),"accountId":account,"loginHash":login,"expires":DateTime::now().timestamp_millis() + RESUME_LIFETIME_MS};
        let expiry = self.account_from_documents(&linked, user)?.expires;
        linked.insert("expires", expiry);
        linked.insert("expiresAt", DateTime::from_millis(expiry));
        let sessions = self.db.collection::<Document>("rustShellLinkedSessions");
        if let Some(previous) = previous {
            self.revoke_linked_session_by_key(&mut tx, &hash(previous))
                .await?;
        }
        sessions
            .insert_one(linked)
            .session(&mut tx)
            .await
            .map_err(storage_error("handoff.publish"))?;
        super::writes::commit_once_more_if_unknown(&mut tx).await
        }).await?;
        Ok(token)
    }

    pub(crate) async fn logout_other_sessions(&self, token: &str) -> Result<(), Error> {
        let key = hash(token);
        let mut write = self.begin_write_with_key(&key).await?;
        let (tx, account) = write.parts();
        let id = &account.account_id;
        let users = self.db.collection::<Document>("users");
        let links = self.db.collection::<Document>("rustShellLinkedSessions");
        // A handoff and its original Meteor client can share the same resume token.
        // Rotate it behind this cookie, keeping the original authentication deadline.
        let fresh = token_hash(&super::login::secret()?);
        let err = |error| storage_error("sessions.logout_others")(error);
        let resume = doc! {"hashedToken": &fresh, "when": account.login_issued_at};
        users
            .update_one(
                doc! {"_id": id},
                doc! {"$set":{"services.resume.loginTokens":[resume]}},
            )
            .session(&mut *tx)
            .await
            .map_err(err)?;
        links
            .update_one(
                doc! {"_id":&key},
                doc! {"$set":{"loginHash":fresh,"nativeResume":true}},
            )
            .session(&mut *tx)
            .await
            .map_err(err)?;
        links
            .delete_many(doc! {"accountId":id,"_id":{"$ne":&key}})
            .session(&mut *tx)
            .await
            .map_err(err)?;
        self.db
            .collection::<Document>("rustShellLoginGrants")
            .delete_many(doc! {"accountId":id})
            .session(&mut *tx)
            .await
            .map_err(err)?;
        let credentials =
            super::account_settings::credential_ids(&account.user, "loginCredentials");
        users
            .update_many(
                doc! {"_id":{"$in":credentials},"loginCredentials":{"$exists":false},"type":{"$ne":"account"},
                    "services.resume.loginTokens":{"$exists":true}},
                doc! {"$unset":{"services.resume.loginTokens":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(err)?;

        let others = doc! {"userId":id,"rustOwnerLogin":{"$ne":&key},
        "rustRecipientLogin":{"$ne":&key},"rustSharedLogin":{"$ne":&key}};
        self.delete_views(tx, others).await?;
        write.finish(Ok(())).await
    }

    pub(super) async fn delete_views(
        &self,
        tx: &mut ClientSession,
        filter: Document,
    ) -> Result<(), Error> {
        let views = self.db.collection::<Document>("sessions");
        let err = |error| storage_error("sessions.close_linked_views")(error);
        let mut pending = filter.clone();
        pending.insert("powerboxView.fulfill.token", doc! {"$exists":true});
        let mut cursor = views
            .find(pending)
            .projection(doc! {"powerboxView.fulfill.token":1,"powerboxRequest.requestingSession":1})
            .session(&mut *tx)
            .await
            .map_err(err)?;
        while let Some(row) = cursor.next(&mut *tx).await.transpose().map_err(err)? {
            self.revoke_pending_result(tx, &row).await?;
        }
        views
            .delete_many(filter)
            .session(&mut *tx)
            .await
            .map_err(err)?;
        Ok(())
    }

    pub(super) async fn revoke_linked_session_by_key(
        &self,
        tx: &mut ClientSession,
        key: &str,
    ) -> Result<(), Error> {
        // View issuance writes the same link before publishing a bound view.
        let link = self
            .db
            .collection::<Document>("rustShellLinkedSessions")
            .find_one_and_delete(doc! {"_id":key})
            .projection(doc! {"nativeResume":1,"accountId":1,"loginHash":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sessions.revoke"))?;
        if let Some(link) = link.filter(|l| l.get_bool("nativeResume").unwrap_or(false)) {
            // A native resume secret is never exposed to a Meteor client. A
            // handoff source, on the other hand, can still have live siblings.
            self.db.collection::<Document>("users").update_one(
                doc! {"_id":link.get_str("accountId").map_err(|_| denied())?},
                doc! {"$pull":{"services.resume.loginTokens":{"hashedToken":link.get_str("loginHash").map_err(|_| denied())?}}},
            ).session(&mut *tx).await.map_err(storage_error("sessions.remove_native_resume"))?;
        }
        let bound = doc! {"$or":[
            {"rustOwnerLogin":key}, {"rustRecipientLogin":key}, {"rustSharedLogin":key}
        ]};
        self.delete_views(tx, bound).await
    }

    /// Meteor runs this expiration in side-by-side mode. The same indexed
    /// deadline bounds abandoned native and imported Meteor sources in standalone.
    pub(crate) async fn expire_resume_tokens(&self) -> Result<(), Error> {
        use mongodb::bson::DateTime;
        let cutoff = DateTime::now().timestamp_millis() - RESUME_LIFETIME_MS;
        // Early Meteor installations stored millisecond numbers instead of BSON dates.
        for deadline in [
            mongodb::bson::Bson::DateTime(DateTime::from_millis(cutoff)),
            cutoff.into(),
        ] {
            self.db
                .collection::<Document>("users")
                .update_many(
                    doc! {"services.resume.loginTokens.when":{"$lte":&deadline}},
                    doc! {"$pull":{"services.resume.loginTokens":{"when":{"$lte":deadline}}}},
                )
                .await
                .map_err(storage_error("sessions.expire_resume_tokens"))?;
        }
        Ok(())
    }

    pub async fn revoke(&self, token: &str) -> Result<(), Error> {
        super::writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("sessions.revoke_begin"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("sessions.revoke_begin"))?;
            self.revoke_linked_session_by_key(&mut tx, &hash(token))
                .await?;
            super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}

#[cfg(test)]
mod tests;
