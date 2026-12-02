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

// Old shells recognize only "sha-256". A distinct format makes older
// consumers fail closed even when sharing the same pending-code allowance.
pub(super) const CODE_FORMAT: &str = "sha-256-scoped-v1";

#[derive(Clone, Copy)]
pub(super) enum EmailPurpose<'a> {
    Login,
    Link { account: &'a str, allow_login: bool },
    Powerbox { account: &'a str, session: &'a str },
}

impl EmailPurpose<'_> {
    fn binding(&self) -> Document {
        match self {
            Self::Login => doc! {"kind":"login"},
            Self::Link {
                account,
                allow_login,
            } => doc! {"kind":"link","account":*account,"allowLogin":*allow_login},
            Self::Powerbox { account, session } => {
                doc! {"kind":"powerbox","account":*account,"session":*session}
            }
        }
    }
}

impl Repository {
    pub(super) async fn consume_email_code(
        &self,
        tx: &mut mongodb::ClientSession,
        email: &str,
        code: &str,
        purpose: EmailPurpose<'_>,
    ) -> Result<Document, Error> {
        if email.is_empty() || code.trim().is_empty() {
            return Err(Error::InvalidEmailCode);
        }
        let selector =
            doc! {"algorithm":CODE_FORMAT,"digest":hash(code.trim()),"purpose":purpose.binding()};
        let mut live = selector.clone();
        live.insert(
            "createdAt",
            doc! {"$gt":DateTime::from_millis(DateTime::now().timestamp_millis()-3_600_000)},
        );
        self.db.collection::<Document>("users").find_one_and_update(
            doc! {"type":"credential","services.email.email":email,"services.email.tokens":{"$elemMatch":live}},
            doc! {"$pull":{"services.email.tokens":selector}}
        ).return_document(ReturnDocument::After).session(tx).await
            .map_err(storage_error("email.consume_code"))?.ok_or(Error::InvalidEmailCode)
    }

    pub(super) async fn mail_settings(
        &self,
        tx: &mut mongodb::ClientSession,
    ) -> Result<MailSettings, Error> {
        let settings = self.db.collection::<Document>("settings");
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
        smtp_settings(smtp, string(&title, "value"))
    }
    pub async fn charge_grain_mail(&self, owner: &str) -> Result<MailSettings, Error> {
        let smtp = self
            .find("settings", doc! {"_id":"smtpConfig"})
            .await?
            .unwrap_or_default();
        let settings = smtp_settings(smtp, String::new())?;
        // Share the account's UTC day and count with Meteor invitation mail.
        let today = doc! {"$dateTrunc":{"date":"$$NOW","unit":"day"}};
        let previous_day = doc! {"$lt":[{"$ifNull":["$dailySentMailDay",&today]},&today]};
        let used = doc! {"$cond":[previous_day,0,{"$ifNull":["$dailySentMailCount",0]}]};
        let updated = self.db.collection::<Document>("users").update_one(
            doc! {"_id":owner,"$expr":{"$lt":[&used,50]}},
            vec![doc! {"$set":{"dailySentMailCount":{"$add":[used,1]},"dailySentMailDay":{"$max":["$dailySentMailDay",today]}}}],
        ).await.map_err(storage_error("email.charge_grain"))?;
        if updated.matched_count == 0 {
            return Err(Error::Invalid(
                "You have reached your e-mail sending limit for today (50 e-mails per account).",
            ));
        }
        Ok(settings)
    }
    pub async fn prepare_verification_email(
        &self,
        token: &str,
        email: &str,
        code: &str,
        allow_login: bool,
    ) -> Result<VerificationEmail, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .issue_email_code(
                tx,
                email,
                code,
                EmailPurpose::Link {
                    account: &account.account_id,
                    allow_login,
                },
            )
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
        let result = self
            .issue_email_code(&mut tx, email, code, EmailPurpose::Login)
            .await;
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
        purpose: EmailPurpose<'_>,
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
        let mail = self.mail_settings(tx).await?;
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
            return Err(Error::Invalid("Three codes are pending for this address. Use a code for this request or wait for a code to expire."));
        }
        let digest = hash(code);
        users.update_one(doc!{"_id":&id},doc!{"$push":{"services.email.tokens":{"digest":&digest,"algorithm":CODE_FORMAT,"purpose":purpose.binding(),"createdAt":now}}})
        .session(&mut *tx).await.map_err(storage_error("email.issue_code"))?;
        Ok(VerificationEmail {
            credential_id: id,
            account_key: match purpose {
                EmailPurpose::Link { account, .. } => Some(hash(account)),
                _ => None,
            },
            digest,
            settings: mail,
        })
    }
    pub async fn discard_verification_email(
        &self,
        issued: &VerificationEmail,
    ) -> Result<(), Error> {
        self.db.collection::<Document>("users").update_one(doc!{"_id":&issued.credential_id},doc!{"$pull":{"services.email.tokens":{"algorithm":CODE_FORMAT,"digest":&issued.digest}}})
            .await.map_err(storage_error("email.discard_failed_delivery"))?;
        Ok(())
    }
}

fn smtp_settings(smtp: Document, server_title: String) -> Result<MailSettings, Error> {
    let invalid = || Error::Invalid("Invalid SMTP port.");
    let port = match at(&smtp, "value.port") {
        None => 25,
        Some(mongodb::bson::Bson::String(text)) => text.parse::<u16>().map_err(|_| invalid())?,
        value => super::app_updates::number(value)
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(invalid)?,
    };
    if port == 0 {
        return Err(invalid());
    }
    Ok(MailSettings {
        hostname: string(&smtp, "value.hostname"),
        port,
        username: string(&smtp, "value.auth.user"),
        password: string(&smtp, "value.auth.pass"),
        return_address: string(&smtp, "value.returnAddress"),
        server_title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn email_code_requires_original_workflow_account_privilege_and_request() {
        use EmailPurpose::*;
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let email = "alice@example.test";
        let code = "sample-code";
        let mut tx = repo.db.client().start_session().await.unwrap();
        let cases = [
            Login,
            Link {
                account: "alice",
                allow_login: false,
            },
            Link {
                account: "alice",
                allow_login: true,
            },
            Link {
                account: "bob",
                allow_login: false,
            },
            Powerbox {
                account: "alice",
                session: "request-1",
            },
            Powerbox {
                account: "alice",
                session: "request-2",
            },
        ];
        let users = repo.db.collection::<Document>("users");
        users
            .insert_one(
                doc! {"_id":"credential","type":"credential","services":{"email":{"email":email}}},
            )
            .await
            .unwrap();
        for (i, issued) in cases.iter().enumerate() {
            let record = doc! {"digest":hash(code),"algorithm":CODE_FORMAT,"purpose":issued.binding(),"createdAt":DateTime::now()};
            users
                .update_one(
                    doc! {"_id":"credential"},
                    doc! {"$set":{"services.email.tokens":[record]}},
                )
                .await
                .unwrap();
            for (j, other) in cases.iter().enumerate() {
                if i != j {
                    assert!(matches!(
                        repo.consume_email_code(&mut tx, email, code, *other).await,
                        Err(Error::InvalidEmailCode)
                    ));
                }
            }
            repo.consume_email_code(&mut tx, email, code, *issued)
                .await
                .unwrap();
            assert!(matches!(
                repo.consume_email_code(&mut tx, email, code, *issued).await,
                Err(Error::InvalidEmailCode)
            ));
        }
    }

    #[test]
    fn smtp_port_accepts_existing_numeric_encodings_and_rejects_malformed_settings() {
        for port in [
            doc! {"port":465.0},
            doc! {"port":465_i64},
            doc! {"port":"465"},
        ] {
            assert_eq!(
                smtp_settings(doc! {"value":port}, String::new())
                    .unwrap()
                    .port,
                465
            );
        }
        for invalid in [
            doc! {"port":465.5},
            doc! {"port":65536},
            doc! {"port":0},
            doc! {"port":"bad"},
            doc! {"port":null},
        ] {
            assert!(smtp_settings(doc! {"value":invalid}, String::new()).is_err());
        }
        secure: at(&smtp, "value.secure")
            .map(|v| v.as_bool().ok_or(Error::Invalid("Invalid SMTP TLS mode.")))
            .transpose()?,
        ca_pem: at(&smtp, "value.caPem")
            .map(|v| {
                v.as_str()
                    .ok_or(Error::Invalid("Invalid SMTP CA certificate."))
            })
            .transpose()?
            .unwrap_or_default()
            .to_owned(),
        assert_eq!(smtp_settings(doc! {}, String::new()).unwrap().port, 25);
    }
}
