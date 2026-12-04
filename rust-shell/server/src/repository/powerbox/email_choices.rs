//! List eligible credentials and issue a tab-bound proof from the same account's Powerbox.
use super::*;
use crate::sandstorm_capnp::{email_capnp::verified_email, powerbox_capnp::powerbox_descriptor};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE},
    Engine,
};
use capnp::traits::HasTypeId;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
pub(super) struct EmailFilter {
    typed: bool,
    verifier: Option<Vec<u8>>,
    address: String,
    domain: String,
}
impl EmailFilter {
    pub(super) fn from_tag(tag: &crate::powerbox::descriptor::Tag) -> Result<Option<Self>, Error> {
        if tag.id != verified_email::Client::TYPE_ID.to_string() {
            return Ok(None);
        }
        let Some(bytes) = &tag.value else {
            return Ok(Some(Self {
                typed: true,
                ..Default::default()
            }));
        };
        let parse = || -> capnp::Result<Self> {
            let msg =
                capnp::serialize::read_message(bytes.as_slice(), crate::transport::options())?;
            let tag = msg.get_root::<verified_email::powerbox_tag::Reader>()?;
            Ok(Self {
                typed: true,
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

// Tags in one clause must describe the same proof and therefore the same verifier.
impl EmailFilter {
    fn covers(&self, other: &Self) -> bool {
        (!self.typed || other.typed)
            && (self.verifier.is_none() || self.verifier == other.verifier)
            && (self.address.is_empty() || self.address == other.address)
            && (self.domain.is_empty()
                || self.domain.eq_ignore_ascii_case(&other.domain)
                || (!other.address.is_empty() && self.matches(&other.address)))
    }
    fn intersect(mut self, other: Self) -> Option<Self> {
        if self.verifier.is_some() && other.verifier.is_some() && self.verifier != other.verifier {
            return None;
        }
        self.typed |= other.typed;
        self.verifier = self.verifier.or(other.verifier);
        if !other.address.is_empty() {
            if !self.address.is_empty() && self.address != other.address {
                return None;
            }
            self.address = other.address;
        }
        if !other.domain.is_empty() {
            if !self.domain.is_empty() && !self.domain.eq_ignore_ascii_case(&other.domain) {
                return None;
            }
            self.domain = other.domain;
        }
        (self.address.is_empty() || self.matches(&self.address)).then_some(self)
    }
}

fn best_email_rule<'a>(
    rules: impl Iterator<Item = &'a (Quality, EmailFilter)>,
) -> Option<&'a (Quality, EmailFilter)> {
    crate::powerbox::descriptor::best_rule(rules, |a, b| a.1.covers(&b.1), |r| r.0)
}

#[derive(Clone, Default)]
pub(crate) struct EmailQuery(Vec<(super::Quality, EmailFilter)>);
impl EmailQuery {
    pub(super) fn parse(
        clauses: &[crate::powerbox::descriptor::Clause],
    ) -> Result<Option<Self>, Error> {
        let mut rules = Vec::new();
        for clause in clauses
            .iter()
            .filter(|c| c.only(verified_email::Client::TYPE_ID))
        {
            let mut merged = Some(EmailFilter::default());
            for tag in &clause.tags {
                let filter = EmailFilter::from_tag(tag)?.expect("verified email tag");
                merged = merged.and_then(|m| m.intersect(filter));
            }
            if let Some(filter) = merged {
                rules.push((clause.quality, filter));
            }
        }
        rules.sort_by_key(|(quality, filter)| {
            (
                *quality != super::Quality::Preferred,
                filter.verifier.is_none(),
            )
        });
        Ok(rules
            .iter()
            .any(|(q, _)| *q != super::Quality::Unacceptable)
            .then_some(Self(rules)))
    }
}

#[derive(Default)]
pub(crate) struct EmailChoices {
    pub addresses: BTreeSet<String>,
    pub preferred_addresses: BTreeSet<String>,
    pub prefer_add: bool,
    pub add: bool,
    pub enabled: bool,
}

// Read credentials, settings, and verifier restrictions once per snapshot. Compound
// queries can then match any number of clauses without additional Mongo reads.
struct EmailSources {
    enabled: bool,
    addresses: Vec<(String, String)>,
    verifiers: BTreeMap<String, Option<BTreeSet<String>>>,
}
impl EmailSources {
    fn choices(&self, filter: &EmailFilter) -> EmailChoices {
        let services = match &filter.verifier {
            None => None,
            Some(id) => match self.verifiers.get(&STANDARD.encode(id)) {
                Some(value) => value.as_ref(),
                None => return EmailChoices::default(),
            },
        };
        let allowed = |name: &str| services.is_none_or(|s| s.contains(name));
        EmailChoices {
            preferred_addresses: Default::default(),
            prefer_add: false,
            enabled: self.enabled,
            add: allowed("email"),
            addresses: self
                .addresses
                .iter()
                .filter(|(service, address)| allowed(service) && filter.matches(address))
                .map(|(_, a)| a.clone())
                .collect(),
        }
    }
}
impl Repository {
    async fn email_sources(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        query: &EmailQuery,
    ) -> Result<EmailSources, Error> {
        let settings = self.authentication_settings(tx, false).await?;
        let mut sources = EmailSources {
            enabled: settings.options.email,
            addresses: Vec::new(),
            verifiers: BTreeMap::new(),
        };
        for credential in self.ordered_credentials(&account.user, tx).await? {
            let Ok(fields) = credential.get_document("services") else {
                continue;
            };
            let mut names = fields.keys().filter(|k| k.as_str() != "resume");
            let Some(name) = names.next() else { continue };
            if names.next().is_some() {
                continue;
            }
            for address in super::super::account_settings::verified_emails(
                &credential,
                &settings.ldap_email_field,
            ) {
                sources.addresses.push((name.clone(), address));
            }
        }
        let ids: BTreeSet<_> = query
            .0
            .iter()
            .filter_map(|(_, f)| f.verifier.as_ref().map(|id| STANDARD.encode(id)))
            .collect();
        if !ids.is_empty() {
            let mut rows = self
                .db
                .collection::<Document>("apiTokens")
                .find(doc! {"frontendRef.emailVerifier.id":{"$in":Vec::from_iter(ids)}})
                .projection(doc! {"frontendRef.emailVerifier":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.email_verifiers"))?;
            while let Some(row) = rows
                .next(&mut *tx)
                .await
                .transpose()
                .map_err(storage_error("powerbox.email_verifiers"))?
            {
                let id = string(&row, "frontendRef.emailVerifier.id");
                let services = match at(&row, "frontendRef.emailVerifier.services") {
                    None | Some(Bson::Null) => None,
                    Some(Bson::Array(names)) => Some(
                        names
                            .iter()
                            .map(|v| v.as_str().map(str::to_owned).ok_or(Error::GrainUnavailable))
                            .collect::<Result<BTreeSet<_>, _>>()?,
                    ),
                    _ => return Err(Error::GrainUnavailable),
                };
                if sources
                    .verifiers
                    .insert(id, services.clone())
                    .is_some_and(|prior| prior != services)
                {
                    return Err(Error::GrainUnavailable);
                }
            }
        }
        Ok(sources)
    }

    pub(super) async fn email_choices(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        query: &EmailQuery,
    ) -> Result<EmailChoices, Error> {
        let sources = self.email_sources(tx, account, query).await?;
        let mut choices = EmailChoices::default();
        let found: Vec<_> = query
            .0
            .iter()
            .map(|rule| (rule, sources.choices(&rule.1)))
            .collect();
        let addresses: BTreeSet<_> = found.iter().flat_map(|(_, c)| c.addresses.iter()).collect();
        for address in addresses {
            if let Some((quality, _)) = best_email_rule(
                found
                    .iter()
                    .filter(|(_, c)| c.addresses.contains(address))
                    .map(|(rule, _)| *rule),
            ) {
                if *quality == Quality::Preferred {
                    choices.preferred_addresses.insert(address.clone());
                }
                choices.addresses.insert(address.clone());
            }
        }
        for ((quality, candidate), possible) in &found {
            if *quality != Quality::Unacceptable
                && possible.add
                && best_email_rule(
                    found
                        .iter()
                        .filter(|((_, f), c)| c.add && f.covers(candidate))
                        .map(|(rule, _)| *rule),
                )
                .is_some()
            {
                choices.prefer_add |= *quality == Quality::Preferred;
                choices.add = true;
                choices.enabled |= possible.enabled;
            }
        }
        Ok(choices)
    }

    async fn select_email_filter<'a>(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        query: &'a EmailQuery,
        address: &str,
        new: bool,
    ) -> Result<&'a EmailFilter, Error> {
        let sources = self.email_sources(tx, account, query).await?;
        best_email_rule(query.0.iter().filter(|(_, filter)| {
            if !filter.matches(address) {
                return false;
            }
            let choices = sources.choices(filter);
            if new {
                choices.add && choices.enabled
            } else {
                choices.addresses.contains(address)
            }
        }))
        .map(|(_, f)| f)
        .ok_or(Error::GrainUnavailable)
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
            self.select_email_filter(tx, account, query, address, true)
                .await?;
            self.issue_email_code(
                tx,
                address,
                code,
                super::super::email_delivery::EmailPurpose::Powerbox {
                    account: &account.account_id,
                    session: chain.last().ok_or(Error::GrainUnavailable)?,
                },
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
                let filter=self.select_email_filter(tx,account,query,address,code.is_some()).await?;
                let session = chain.last().ok_or(Error::GrainUnavailable)?;
                if let Some(code)=code {self.link_verified_email(tx,account,address,code,super::super::email_delivery::EmailPurpose::Powerbox {account:&account.account_id,session}).await?;}
                let tab = self.db.collection::<Document>("sessions")
                    .find_one(doc! { "_id": session })
                    .projection(doc! { "tabId": 1 })
                    .session(&mut *tx).await.map_err(storage_error("powerbox.email_tab"))?
                    .ok_or(Error::GrainUnavailable)?;
                let mut proof = doc! { "address": address, "tabId": tab.get_str("tabId").map_err(|_| Error::GrainUnavailable)? };
                if let Some(id) = &filter.verifier {
                    proof.insert("verifierId", STANDARD.encode(id));
                }
                let grant = doc! {
                    "_id": token_hash(token), "owner": owner,
                    "frontendRef": { "verifiedEmail": proof }, "created": DateTime::now()
                };
                self.db.collection::<Document>("apiTokens").insert_one(grant)
                    .session(tx).await.map_err(storage_error("powerbox.issue_email_proof"))?;
                filter.descriptor()
            }.await;
            write.finish(outcome).await
        }).await
    }
}
