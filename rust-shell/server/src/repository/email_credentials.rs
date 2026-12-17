//! Consume an existing email code and publish its account link in one transaction.
//! Sign-in uses the separate shared login transaction.
use super::{
    email_delivery::EmailPurpose, error::storage_error, presentation::string, Error, Repository,
};
use crate::{
    domain::{CredentialProfile, VerifiedCredential},
    read_model::AccountSettings,
};
use mongodb::bson::{doc, Document};

// Match the existing email credential's profile defaults, including vanity domains.
pub(super) fn filter_handle(value: &str) -> String {
    let mut out = String::new();
    let mut replacing = false;
    for c in value.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
            replacing = false;
        } else if !replacing {
            out.push('_');
            replacing = true;
        }
    }
    out
}
pub(super) fn email_handle(email: &str) -> String {
    let mut parts = email.split('@');
    let local = parts.next().unwrap_or("").split('+').next().unwrap_or("");
    let domain: Vec<_> = parts.next().unwrap_or("").split('.').collect();
    let base = filter_handle(local);
    if domain.last() == Some(&"name") {
        filter_handle(&domain[..domain.len() - 1].join("."))
    } else if [
        "me",
        "self",
        "contact",
        "admin",
        "administrator",
        "root",
        "info",
        "sandstorm",
        "sandstormio",
        "inbox",
        "indiegogo",
        "mail",
        "email",
    ]
    .contains(&base.as_str())
    {
        filter_handle(domain[0])
    } else {
        base
    }
}
impl Repository {
    pub async fn verify_email_credential(
        &self,
        token: &str,
        email: &str,
        code: &str,
        allow_login: bool,
    ) -> Result<AccountSettings, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .link_verified_email(
                tx,
                account,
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

    pub(super) async fn link_verified_email(
        &self,
        tx: &mut mongodb::ClientSession,
        account: &super::sessions::Account,
        email: &str,
        code: &str,
        purpose: EmailPurpose<'_>,
    ) -> Result<AccountSettings, Error> {
        // Serialize against disabling email login while this code is checked.
        if self
            .db
            .collection::<Document>("settings")
            .update_one(
                doc! {"_id":"emailToken","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("email.enabled"))?
            .matched_count
            == 0
        {
            return Err(Error::Invalid("Email login is disabled."));
        }
        let allow_login = matches!(
            purpose,
            EmailPurpose::Link {
                allow_login: true,
                ..
            }
        );
        let credential = self.consume_email_code(tx, email, code, purpose).await?;
        let id = string(&credential, "_id");
        let fallback = email_handle(email);
        let default = |field: &str, fallback: &str| {
            let value = string(&credential, field);
            if value.is_empty() {
                fallback.to_owned()
            } else {
                value
            }
        };
        let picture = string(&credential, "profile.picture");
        let verified = VerifiedCredential {
            account_id: account.account_id.clone(),
            id: id.clone(),
            allow_login,
            profile: CredentialProfile {
                name: default("profile.name", &fallback),
                handle: default("profile.handle", &fallback),
                pronoun: default("profile.pronoun", "neutral"),
                identicon: id,
                picture: if picture.is_empty() {
                    None
                } else {
                    Some(picture)
                },
            },
        };
        self.link_credential_in_transaction(account, &verified, tx)
            .await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn email_profile_defaults_follow_existing_handle_rules() {
        for (email, handle) in [
            ("Alice+tag@example.test", "alice"),
            ("me@Alice.Example", "alice"),
            ("contact@first.last.name", "first_last"),
            ("A..B@example.test", "a_b"),
            ("a__b@example.test", "a__b"),
        ] {
            assert_eq!(email_handle(email), handle);
        }
    }
}
