//! Server invitations use the existing signupKeys collection so previously issued links work.
use super::{error::storage_error, login, presentation::truth, Error, Repository};
use mongodb::bson::{doc, Document};

impl Repository {
    async fn invitation_admin(
        &self,
        token: &str,
    ) -> Result<super::writes::AuthorizedTransaction, Error> {
        let mut write = self.begin_write(token).await?;
        if !write.parts().1.user.get_bool("isAdmin").unwrap_or(false) {
            return write.abort(Err(Error::AdminRequired)).await;
        }
        Ok(write)
    }

    async fn insert_invitation(
        &self,
        tx: &mut mongodb::ClientSession,
        mut fields: Document,
    ) -> Result<String, Error> {
        let key = login::secret()?;
        fields.insert("_id", &key);
        fields.insert("used", false);
        self.db
            .collection::<Document>("signupKeys")
            .insert_one(fields)
            .session(tx)
            .await
            .map_err(storage_error("invitation.create"))?;
        Ok(key)
    }

    pub(crate) async fn create_invitation(&self, token: &str) -> Result<String, Error> {
        let mut write = self.invitation_admin(token).await?;
        let key = self
            .insert_invitation(write.parts().0, doc! {"note":""})
            .await?;
        write.finish(Ok(key)).await
    }

    pub(crate) async fn prepare_email_invitation(
        &self,
        token: &str,
        email: &str,
    ) -> Result<(String, crate::domain::MailSettings), Error> {
        let mut write = self.invitation_admin(token).await?;
        let (tx, _) = write.parts();
        let config = self.mail_settings(tx).await?;
        let key = self.insert_invitation(tx, doc!{"email":email,"note":format!("E-mail invite to {email}"),"definitelySent":false}).await?;
        write.finish(Ok((key, config))).await
    }

    pub(crate) async fn mark_invitation_sent(&self, key: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("signupKeys")
            .update_one(doc! {"_id":key}, doc! {"$set":{"definitelySent":true}})
            .await
            .map_err(storage_error("invitation.sent"))?;
        Ok(())
    }

    pub(crate) async fn accept_invitation(&self, token: &str, key: &str) -> Result<(), Error> {
        super::writes::retry_aborted(|| self.accept_invitation_once(token, key)).await
    }

    async fn accept_invitation_once(&self, token: &str, key: &str) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        if truth(account.user.get("signupKey")) {
            return write.abort(Ok(())).await;
        }
        if account.user.contains_key("expires")
            || account
                .user
                .get_array("loginCredentials")
                .map_or(true, Vec::is_empty)
        {
            return write
                .abort(Err(Error::Invalid(
                    "Sign in with a permanent account to accept an invitation.",
                )))
                .await;
        }
        let invite = self
            .db
            .collection::<Document>("signupKeys")
            .find_one_and_update(
                doc! {"_id":key,"used":{"$in":[false, mongodb::bson::Bson::Null]}},
                doc! {"$set":{"used":true}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("invitation.consume"))?
            .ok_or(Error::Invalid(
                "This invitation is invalid or has already been used.",
            ))?;
        if invite.contains_key("payments")
            || account
                .user
                .get_document("payments")
                .is_ok_and(|p| p.contains_key("id"))
        {
            return write
                .abort(Err(Error::Invalid(
                    "Invitations involving billing are unsupported.",
                )))
                .await;
        }
        let mut fields = doc! {"signupKey":key};
        for (source, target) in [
            ("note", "signupNote"),
            ("email", "signupEmail"),
            ("quota", "quota"),
            ("plan", "plan"),
        ] {
            if let Some(value) = invite.get(source) {
                fields.insert(target, value.clone());
            }
        }
        self.db
            .collection::<Document>("users")
            .update_one(doc! {"_id":&account.account_id}, doc! {"$set":fields})
            .session(tx)
            .await
            .map_err(storage_error("invitation.accept"))?;
        write.finish(Ok(())).await
    }
}
