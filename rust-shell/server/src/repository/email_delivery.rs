//! Native issuance of account-verification codes. SMTP is an application effect.
use super::{
    error::storage_error,
    grain_policy::credential_in_organization,
    hash,
    presentation::{at, string, truth},
    Error, Repository,
};
use crate::domain::{MailSettings, VerificationEmail};
use mongodb::{
    bson::{doc, DateTime, Document},
    options::ReturnDocument,
};

impl Repository {
    pub async fn prepare_verification_email(
        &self,
        token: &str,
        email: &str,
        code: &str,
    ) -> Result<VerificationEmail, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .issue_email_code(tx, email, code, Some(hash(&account.account_id)))
            .await;
        write.finish(outcome).await
    }

    pub async fn prepare_login_email(
        &self,
        email: &str,
        code: &str,
    ) -> Result<VerificationEmail, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("email.begin"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("email.begin"))?;
        let result = self.issue_email_code(&mut tx, email, code, None).await;
        match result {
            Ok(value) => {
                super::writes::commit_once_more_if_unknown(&mut tx).await?;
                Ok(value)
            }
            Err(error) => {
                let _ = tx.abort_transaction().await;
                Err(error)
            }
        }
    }

    pub(super) async fn issue_email_code(
        &self,
        tx: &mut mongodb::ClientSession,
        email: &str,
        code: &str,
        account_key: Option<String>,
    ) -> Result<VerificationEmail, Error> {
        let settings = self.db.collection::<Document>("settings");
        if settings
            .update_one(
                doc! {"_id":"emailToken","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.issue_enabled"))?
            .matched_count
            == 0
        {
            return Err(Error::Invalid("Email login is disabled."));
        }
        let smtp = settings
            .find_one(doc! {"_id":"smtpConfig"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.smtp_settings"))?
            .unwrap_or_default();
        let title = settings
            .find_one(doc! {"_id":"serverTitle"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.server_title"))?
            .unwrap_or_default();
        let port = at(&smtp, "value.port")
            .and_then(|v| {
                v.as_i32()
                    .map(i64::from)
                    .or_else(|| v.as_i64())
                    .or_else(|| v.as_str()?.parse().ok())
            })
            .unwrap_or(25);
        let mail = MailSettings {
            hostname: string(&smtp, "value.hostname"),
            port: u16::try_from(port)
                .ok()
                .filter(|p| *p > 0)
                .ok_or(Error::Invalid("Invalid SMTP port."))?,
            username: string(&smtp, "value.auth.user"),
            password: string(&smtp, "value.auth.pass"),
            return_address: string(&smtp, "value.returnAddress"),
            server_title: string(&title, "value"),
        };
        let users = self.db.collection::<Document>("users");
        let existing = users
            .find_one(doc! {"services.email.email":email})
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.credential"))?;
        let now = DateTime::now();
        let id = if let Some(existing) = existing {
            string(&existing, "_id")
        } else {
            let id = hash(&format!("email:{email}"));
            let credential = doc! {"_id":&id,"type":"credential","createdAt":now,"profile":{},"services":{"email":{"email":email,"tokens":[]}}};
            let policy = settings
                .find_one_and_update(
                    doc! {"_id":"organizationSettings"},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .return_document(ReturnDocument::After)
                .session(&mut *tx)
                .await
                .map_err(storage_error("email.organization_policy"))?;
            if policy
                .as_ref()
                .is_some_and(|p| truth(at(p, "value.disallowGuests")))
            {
                let membership = settings
                    .find_one_and_update(
                        doc! {"_id":"organizationMembership"},
                        doc! {"$inc":{"rustShellRevision":1}},
                    )
                    .return_document(ReturnDocument::After)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("email.organization_membership"))?;
                if !membership
                    .as_ref()
                    .and_then(|m| m.get_document("value").ok())
                    .is_some_and(|m| credential_in_organization(m, &credential))
                {
                    return Err(Error::Invalid("User not in organization."));
                }
            }
            users
                .insert_one(credential)
                .session(&mut *tx)
                .await
                .map_err(storage_error("email.create_credential"))?;
            id
        };
        // Preserve the existing three-pending-code allowance. Expiry must work
        // even while Meteor's periodic token collector is stopped.
        let cutoff = DateTime::from_millis(now.timestamp_millis() - 3600000);
        let current = users
            .find_one_and_update(
                doc! {"_id":&id},
                doc! {"$pull":{"services.email.tokens":{"createdAt":{"$lte":cutoff}}}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.expire_codes"))?
            .ok_or(Error::Unauthorized)?;
        if at(&current, "services.email.tokens")
            .and_then(|v| v.as_array())
            .is_some_and(|v| v.len() > 2)
        {
            return Err(Error::Invalid("It looks like we sent a log in email to this address not long ago. Please use the one that was already sent (check your spam folder if you can't find it), or wait a while and try again."));
        }
        let digest = hash(code);
        users.update_one(doc!{"_id":&id},doc!{"$push":{"services.email.tokens":{"digest":&digest,"algorithm":"sha-256","createdAt":now}}})
        .session(&mut *tx).await.map_err(storage_error("email.issue_code"))?;
        Ok(VerificationEmail {
            credential_id: id,
            account_key,
            digest,
            settings: mail,
        })
    }
    pub async fn discard_verification_email(
        &self,
        issued: &VerificationEmail,
    ) -> Result<(), Error> {
        self.db.collection::<Document>("users").update_one(doc!{"_id":&issued.credential_id},doc!{"$pull":{"services.email.tokens":{"algorithm":"sha-256","digest":&issued.digest}}})
            .await.map_err(storage_error("email.discard_failed_delivery"))?;
        Ok(())
    }
}
