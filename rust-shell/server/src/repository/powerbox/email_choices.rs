//! List eligible credentials and issue a tab-bound proof from the same account's Powerbox.
use super::*;
use crate::sandstorm_capnp::{email_capnp::verified_email, powerbox_capnp::powerbox_descriptor};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE},
    Engine,
};
use capnp::traits::HasTypeId;
use std::collections::BTreeSet;

#[derive(Clone, Default)]
pub(crate) struct EmailQuery {
    verifier: Option<Vec<u8>>,
    address: String,
    domain: String,
}
impl EmailQuery {
    pub(super) fn from_tag(tag: &crate::powerbox::descriptor::Tag) -> Result<Option<Self>, Error> {
        if tag.id != verified_email::Client::TYPE_ID.to_string() {
            return Ok(None);
        }
        let Some(bytes) = &tag.value else {
            return Ok(Some(Self::default()));
        };
        let parse = || -> capnp::Result<Self> {
            let msg =
                capnp::serialize::read_message(bytes.as_slice(), crate::transport::options())?;
            let tag = msg.get_root::<verified_email::powerbox_tag::Reader>()?;
            Ok(Self {
                verifier: tag
                    .has_verifier_id()
                    .then(|| tag.get_verifier_id().map(Vec::from))
                    .transpose()?,
                address: tag.get_address()?.to_str()?.into(),
                domain: tag.get_domain()?.to_str()?.into(),
            })
        };
        parse()
            .map(Some)
            .map_err(|_| Error::Invalid("Invalid verified-email query."))
    }
    fn matches(&self, email: &str) -> bool {
        (self.address.is_empty() || self.address == email)
            && (self.domain.is_empty()
                || email
                    .rsplit_once('@')
                    .is_some_and(|(_, domain)| domain.eq_ignore_ascii_case(&self.domain)))
    }
    fn descriptor(&self) -> Result<String, Error> {
        let mut msg = capnp::message::Builder::new_default();
        let mut tag = msg
            .init_root::<powerbox_descriptor::Builder>()
            .init_tags(1)
            .get(0);
        tag.set_id(verified_email::Client::TYPE_ID);
        if let Some(id) = &self.verifier {
            tag.init_value()
                .init_as::<verified_email::powerbox_tag::Builder>()
                .set_verifier_id(id);
        }
        let mut bytes = Vec::new();
        capnp::serialize_packed::write_message(&mut bytes, &msg).map_err(|_| Error::Unavailable)?;
        Ok(URL_SAFE.encode(bytes))
    }
}

#[derive(Default)]
pub(crate) struct EmailChoices {
    pub addresses: BTreeSet<String>,
    pub add: bool,
    pub enabled: bool,
}

impl Repository {
    pub(super) async fn email_choices(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        query: &EmailQuery,
    ) -> Result<EmailChoices, Error> {
        let services = if let Some(id) = &query.verifier {
            let Some(row) = self
                .db
                .collection::<Document>("apiTokens")
                .find_one(doc! {"frontendRef.emailVerifier.id":STANDARD.encode(id)})
                .projection(doc! {"frontendRef.emailVerifier.services":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.email_verifier"))?
            else {
                return Ok(EmailChoices::default());
            };
            match at(&row, "frontendRef.emailVerifier.services") {
                None | Some(Bson::Null) => None,
                Some(Bson::Array(names)) => Some(
                    names
                        .iter()
                        .map(|name| {
                            name.as_str()
                                .map(str::to_owned)
                                .ok_or(Error::GrainUnavailable)
                        })
                        .collect::<Result<BTreeSet<_>, _>>()?,
                ),
                _ => return Err(Error::GrainUnavailable),
            }
        } else {
            None
        };
        let settings = self.authentication_settings(tx, false).await?;
        let mut result = EmailChoices {
            add: services.as_ref().is_none_or(|s| s.contains("email")),
            enabled: settings.options.email,
            ..Default::default()
        };
        for credential in self.ordered_credentials(&account.user, tx).await? {
            let Ok(fields) = credential.get_document("services") else {
                continue;
            };
            let mut names = fields.keys().filter(|k| k.as_str() != "resume");
            let Some(name) = names.next() else { continue };
            if names.next().is_some() || services.as_ref().is_some_and(|s| !s.contains(name)) {
                continue;
            }
            result.addresses.extend(
                super::super::account_settings::verified_emails(
                    &credential,
                    &settings.ldap_email_field,
                )
                .into_iter()
                .filter(|email| query.matches(email)),
            );
        }
        Ok(result)
    }

    pub(crate) async fn prepare_powerbox_email(
        &self,
        login: &str,
        chain: &[String],
        query: &EmailQuery,
        address: &str,
        code: &str,
    ) -> Result<crate::domain::VerificationEmail, Error> {
        let mut write = self.begin_write(login).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            self.powerbox_request_owner(tx, login, chain, &account.account_id)
                .await?;
            let choices = self.email_choices(tx, account, query).await?;
            if !choices.add || !choices.enabled || !query.matches(address) {
                return Err(Error::Invalid("Address is unavailable for this request."));
            }
            self.issue_email_code(
                tx,
                address,
                code,
                Some(super::super::hash(&account.account_id)),
            )
            .await
        }
        .await;
        write.finish(outcome).await
    }
    pub(crate) async fn issue_email_proof(
        &self,
        login: &str,
        chain: &[String],
        query: &EmailQuery,
        address: &str,
        code: Option<&str>,
        token: &str,
    ) -> Result<String, Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let owner = self.powerbox_request_owner(tx, login, chain, &account.account_id).await?;
                let choices = self.email_choices(tx, account, query).await?;
                if let Some(code) = code {
                    if !choices.add || !choices.enabled || !query.matches(address) {
                        return Err(Error::GrainUnavailable);
                    }
                    self.link_verified_email(tx, account, address, code, false).await?;
                } else if !choices.addresses.contains(address) {
                    return Err(Error::Invalid("This verified address is no longer available."));
                }
                let session = chain.last().ok_or(Error::GrainUnavailable)?;
                let tab = self.db.collection::<Document>("sessions")
                    .find_one(doc! { "_id": session })
                    .projection(doc! { "tabId": 1 })
                    .session(&mut *tx).await.map_err(storage_error("powerbox.email_tab"))?
                    .ok_or(Error::GrainUnavailable)?;
                let mut proof = doc! { "address": address, "tabId": tab.get_str("tabId").map_err(|_| Error::GrainUnavailable)? };
                if let Some(id) = &query.verifier {
                    proof.insert("verifierId", STANDARD.encode(id));
                }
                let grant = doc! {
                    "_id": token_hash(token), "owner": owner,
                    "frontendRef": { "verifiedEmail": proof }, "created": DateTime::now()
                };
                self.db.collection::<Document>("apiTokens").insert_one(grant)
                    .session(tx).await.map_err(storage_error("powerbox.issue_email_proof"))?;
                query.descriptor()
            }.await;
            write.finish(outcome).await
        }).await
    }
}
