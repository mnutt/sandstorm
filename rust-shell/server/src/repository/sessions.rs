use super::error::storage_error;
use super::presentation::{at, clipped, millis, string};
use super::*;
use mongodb::ClientSession;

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
        // session's own (shorter) expiry remains authoritative too.
        let issued = millis(at(login, "when")).ok_or_else(denied)?;
        let login_expires = issued.saturating_add(90 * 24 * 60 * 60 * 1000);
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
        if grant.get_str("state").ok() != Some(state)
            || grant
                .get_datetime("expires")
                .map_or(true, |t| *t <= DateTime::now())
        {
            return Err(denied());
        }
        let account = grant.get_str("accountId").map_err(|_| denied())?;
        let login = grant.get_str("loginHash").map_err(|_| denied())?;
        let token = super::login::secret()?;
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
        let mut linked = doc! {"_id":hash(&token),"accountId":account,"loginHash":login,"expires":DateTime::now().timestamp_millis() + 12*60*60*1000};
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
        super::writes::commit_once_more_if_unknown(&mut tx).await?;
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
            .update_one(doc! {"_id":&key}, doc! {"$set":{"loginHash":fresh}})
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
        self.db
            .collection::<Document>("rustShellLinkedSessions")
            .delete_one(doc! {"_id":key})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sessions.revoke"))?;
        let bound = doc! {"$or":[
            {"rustOwnerLogin":key}, {"rustRecipientLogin":key}, {"rustSharedLogin":key}
        ]};
        self.delete_views(tx, bound).await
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
