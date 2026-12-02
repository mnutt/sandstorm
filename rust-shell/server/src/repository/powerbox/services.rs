//! Native Powerbox service cards and the grants they authorize.
pub(super) mod contacts;
use super::*;
use crate::powerbox::candidate::{Candidate, Role};
use crate::{
    powerbox::descriptor::Clause,
    sandstorm_capnp::{
        email_capnp::email_verifier, identity_capnp::identity, powerbox_capnp::powerbox_descriptor,
    },
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE},
    Engine,
};
use capnp::traits::HasTypeId;

#[derive(Clone)]
pub(crate) enum ServiceChoice {
    Network(super::network::NetworkChoice),
    PaymentAcceptor {
        sender: String,
        return_address: String,
        settings_url: String,
    },
    Verifier(Option<String>),
    Http {
        url: String,
        credential: Option<crate::oauth::HttpProof>,
    },
    Identity {
        target: String,
        rules: std::sync::Arc<IdentityRules>,
        offered: std::sync::Arc<Vec<IdentityRole>>,
        revision: Option<[u8; 32]>,
    },
}

struct IdentityRoles {
    grain: String,
    width: usize,
    roles: Vec<IdentityRole>,
    revision: Option<[u8; 32]>,
}

#[derive(PartialEq)]
pub(crate) struct IdentityRole {
    key: String,
    title: String,
    assignment: Document,
    mask: Vec<bool>,
}
#[derive(Default)]
pub(crate) struct IdentityRules(Vec<(Quality, Vec<bool>, bool)>);
impl IdentityRules {
    fn parse(clauses: &[Clause]) -> Result<Self, Error> {
        let mut rules = Vec::new();
        for c in clauses.iter().filter(|c| c.only(identity::Client::TYPE_ID)) {
            let mut bits = Vec::new();
            for bytes in c.tags.iter().filter_map(|t| t.value.as_ref()) {
                let mut parse = || -> capnp::Result<()> {
                    let msg = capnp::serialize::read_message(
                        bytes.as_slice(),
                        crate::transport::options(),
                    )?;
                    let permissions = msg
                        .get_root::<identity::powerbox_tag::Reader>()?
                        .get_permissions()?;
                    bits.resize(bits.len().max(permissions.len() as usize), false);
                    for (i, bit) in permissions.iter().enumerate() {
                        bits[i] |= bit;
                    }
                    Ok(())
                };
                parse().map_err(|_| Error::Invalid("Invalid identity query."))?;
            }
            rules.push((c.quality, bits, !c.tags.is_empty()));
        }
        Ok(Self(rules))
    }
    fn quality(&self, mask: &[bool]) -> Option<Quality> {
        let subset = |need: &[bool], have: &[bool]| {
            need.iter()
                .enumerate()
                .all(|(i, bit)| !bit || have.get(i) == Some(&true))
        };
        crate::powerbox::descriptor::best_rule(
            self.0.iter().filter(|(_, bits, _)| subset(bits, mask)),
            |a, b| (!a.2 || b.2) && subset(&a.1, &b.1),
            |r| r.0,
        )
        .map(|r| r.0)
    }
    fn accepts(&self, mask: &[bool]) -> bool {
        self.quality(mask).is_some()
    }
}

pub(super) fn descriptor(
    interface: u64,
    fill: impl FnOnce(capnp::any_pointer::Builder),
) -> Result<String, Error> {
    let mut msg = capnp::message::Builder::new_default();
    let mut tag = msg
        .init_root::<powerbox_descriptor::Builder>()
        .init_tags(1)
        .get(0);
    tag.set_id(interface);
    fill(tag.init_value());
    let mut bytes = Vec::new();
    capnp::serialize_packed::write_message(&mut bytes, &msg).map_err(|_| Error::Unavailable)?;
    Ok(URL_SAFE.encode(bytes))
}
impl Repository {
    async fn verifier_services(
        &self,
        tx: &mut ClientSession,
    ) -> Result<Vec<Option<String>>, Error> {
        let settings = self
            .authentication_settings(
                tx,
                std::env::var("RUST_SHELL_ALLOW_DEV_ACCOUNTS").as_deref() == Ok("true"),
            )
            .await?
            .options;
        let services = [
            ("email", settings.email),
            ("google", settings.google),
            ("github", settings.github),
            ("ldap", settings.ldap),
            ("oidc", settings.oidc),
            ("saml", settings.saml),
            ("dev", settings.dev),
        ];
        Ok(std::iter::once(None)
            .chain(
                services
                    .into_iter()
                    .filter(|(_, on)| *on)
                    .map(|(s, _)| Some(s.into())),
            )
            .collect())
    }

    async fn identity_roles(
        &self,
        tx: &mut ClientSession,
        login: &str,
        lease: &str,
        account: &Account,
        rules: &IdentityRules,
    ) -> Result<IdentityRoles, Error> {
        let (mut grain_doc, mut session) = self
            .sharing_context(tx, login, lease, &account.account_id, doc! {"viewInfo":1})
            .await?;
        let grain = string(&session, "grainId");
        if grain_doc.get_document("cachedViewInfo").is_err() {
            if let Some(info) = session.remove("viewInfo") {
                grain_doc.insert("cachedViewInfo", info);
            }
        }
        let info = grain_doc.get_document("cachedViewInfo").ok();
        let width = info
            .and_then(|i| i.get("permissions"))
            .and_then(Bson::as_array)
            .map_or(0, Vec::len);
        let mut until = i64::MAX;
        let available = self
            .effective_permissions(
                tx,
                &grain,
                super::super::shared_links::Principal::Account(account.account_id.clone()),
                width,
                &mut until,
            )
            .await?;
        let mut roles = Vec::new();
        for (i, role) in info
            .and_then(|i| i.get("roles"))
            .and_then(Bson::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(role) = role.as_document() else {
                continue;
            };
            if truth(role.get("obsolete")) {
                continue;
            }
            let bits = role.get_array("permissions").ok();
            let mask: Vec<_> = available
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    *b && bits.and_then(|v| v.get(i)).and_then(Bson::as_bool) == Some(true)
                })
                .collect();
            if rules.accepts(&mask) {
                roles.push(IdentityRole {
                    key: i.to_string(),
                    title: super::super::sharing::localized(role.get("title"), ""),
                    assignment: doc! {"roleId":i as i64},
                    mask,
                });
            }
        }
        if rules.accepts(&available) {
            roles.push(IdentityRole {
                key: "all".into(),
                title: "All my permissions".into(),
                assignment: doc! {"allAccess":Bson::Null},
                mask: available,
            });
        }
        let revision = if grain_doc.contains_key("rustPendingUpgrade") {
            None
        } else {
            Some(Self::powerbox_view_revision(&grain_doc)?)
        };
        Ok(IdentityRoles {
            grain,
            roles,
            width,
            revision,
        })
    }
    pub(super) async fn service_choices(
        &self,
        tx: &mut ClientSession,
        login: &str,
        chain: &[String],
        account: &Account,
        clauses: &[Clause],
        after_identity: Option<&str>,
    ) -> Result<(Vec<(ServiceChoice, Candidate)>, Option<String>), Error> {
        let mut result = Vec::new();
        let mut next = None;
        if after_identity.is_none() {
            if account.user.get_bool("isAdmin").unwrap_or(false) {
                result.extend(super::network::choices(clauses)?);
            }
            if let Some(quality) = crate::powerbox::descriptor::interface_quality(
                clauses,
                email_verifier::Client::TYPE_ID,
            )? {
                for service in self.verifier_services(tx).await? {
                    result.push((
                        ServiceChoice::Verifier(service.clone()),
                        Candidate {
                            detail: service.unwrap_or_default(),
                            preferred: quality == Quality::Preferred,
                            ..Candidate::titled("Verify email addresses")
                        },
                    ));
                }
            }
        }
        let rules = std::sync::Arc::new(IdentityRules::parse(clauses)?);
        if rules.0.iter().any(|(q, _, _)| *q != Quality::Unacceptable) {
            let available = self
                .identity_roles(
                    tx,
                    login,
                    chain.last().ok_or(Error::GrainUnavailable)?,
                    account,
                    &rules,
                )
                .await?;
            let offered = std::sync::Arc::new(available.roles);
            let preferred = offered
                .iter()
                .any(|role| rules.quality(&role.mask) == Some(Quality::Preferred));
            let roles: Vec<_> = offered
                .iter()
                .map(|role| Role {
                    key: role.key.clone(),
                    title: role.title.clone(),
                })
                .collect();
            if !roles.is_empty() {
                let (people, cursor) = self
                    .contacts_page(tx, account, after_identity, None)
                    .await?;
                next = cursor;
                for person in people {
                    let choice = ServiceChoice::Identity {
                        target: string(&person, "_id"),
                        rules: rules.clone(),
                        offered: offered.clone(),
                        revision: available.revision,
                    };
                    let card = Candidate {
                        identity: true,
                        title: string(&person, "profile.name"),
                        detail: string(&person, "profile.handle"),
                        icon_src: self.canonical_picture(&person, 24),
                        roles: roles.clone(),
                        preferred,
                        ..Candidate::default()
                    };
                    result.push((choice, card));
                }
            }
        }
        Ok((result, next))
    }
    pub(crate) async fn issue_service(
        &self,
        login: &str,
        chain: &[String],
        choice: &ServiceChoice,
        role: &str,
        token: &str,
    ) -> Result<String, Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = self
                .write_service(tx, account, (login, chain), choice, role, token)
                .await;
            write.finish(outcome).await
        })
        .await
    }

    async fn write_service(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        request: (&str, &[String]),
        choice: &ServiceChoice,
        role: &str,
        token: &str,
    ) -> Result<String, Error> {
        let (login, chain) = request;
        let owner = self
            .powerbox_request_owner(tx, login, chain, &account.account_id)
            .await?;
        let tokens = self.db.collection::<Document>("apiTokens");
        let (reference, requirements, descriptor) = match choice {
            ServiceChoice::PaymentAcceptor {
                sender,
                return_address,
                settings_url,
            } => {
                if !self.billing_enabled || !account.user.get_bool("isAdmin").unwrap_or(false) {
                    return Err(Error::Forbidden);
                }
                // The sender is also used in the invoice email headers.
                if sender.is_empty()
                    || sender.chars().any(char::is_control)
                    || !crate::mail::valid_email(return_address)
                {
                    return Err(Error::Invalid(
                        "Enter a sender name and a valid invoice return address.",
                    ));
                }
                if !settings_url.is_empty()
                    && !reqwest::Url::parse(settings_url).is_ok_and(|u| {
                        matches!(u.scheme(), "http" | "https")
                            && u.has_host()
                            && u.username().is_empty()
                            && u.password().is_none()
                    })
                    || settings_url.chars().any(char::is_control)
                {
                    return Err(Error::Invalid(
                        "Enter an HTTP or HTTPS invoice settings URL.",
                    ));
                }
                (
                    doc! {"stripePaymentAcceptor":{"acceptorTitle":sender,"returnAddress":return_address,"settingsUrl":settings_url}},
                    vec![doc! {"userIsAdmin":&account.account_id}],
                    descriptor(
                        crate::sandstorm_capnp::payments_capnp::payment_acceptor::Client::TYPE_ID,
                        |_| {},
                    )?,
                )
            }
            ServiceChoice::Network(network) => {
                if !account.user.get_bool("isAdmin").unwrap_or(false) {
                    return Err(Error::Forbidden);
                }
                (
                    network.reference(),
                    vec![doc! {"userIsAdmin":&account.account_id}],
                    network.descriptor()?,
                )
            }
            ServiceChoice::Http { url, credential } => {
                if let Some(proof) = credential {
                    self.guard_provider_enabled(tx, proof.provider.name())
                        .await?;
                    self.guard_oauth_config(tx, proof.provider, proof.config)
                        .await?;
                }
                let http = super::http_choices::reference(
                    url,
                    credential.as_ref().map(|p| &p.credential),
                    token,
                )?;
                (
                    doc! {"http":http},
                    vec![],
                    descriptor(
                        crate::sandstorm_capnp::api_session_capnp::api_session::Client::TYPE_ID,
                        |_| {},
                    )?,
                )
            }
            ServiceChoice::Verifier(service) => {
                if !self.verifier_services(tx).await?.contains(service) {
                    return Err(Error::GrainUnavailable);
                }
                let mut id = [0; 16];
                getrandom::fill(&mut id).map_err(|_| Error::Unavailable)?;
                let mut verifier = doc! {"id":STANDARD.encode(id)};
                if let Some(name) = service {
                    verifier.insert("services", vec![name]);
                }
                (
                    doc! {"emailVerifier":verifier},
                    vec![],
                    descriptor(email_verifier::Client::TYPE_ID, |_| {})?,
                )
            }
            ServiceChoice::Identity {
                target,
                rules,
                offered,
                revision,
            } => {
                let person = self
                    .contacts_page(tx, account, None, Some(target))
                    .await?
                    .0
                    .pop()
                    .ok_or(Error::GrainUnavailable)?;
                let IdentityRoles {
                    grain,
                    roles,
                    width,
                    revision: current_revision,
                } = self
                    .identity_roles(
                        tx,
                        login,
                        chain.last().ok_or(Error::GrainUnavailable)?,
                        account,
                        rules,
                    )
                    .await?;
                let selected = roles
                    .into_iter()
                    .find(|current| current.key == role && offered.contains(current))
                    .ok_or(Error::Invalid("This permission role is unavailable."))?;
                let title = self
                    .db
                    .collection::<Document>("grains")
                    .find_one(doc! {"_id":&grain})
                    .projection(doc! {"title":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("powerbox.identity_grain"))?
                    .ok_or(Error::GrainUnavailable)?;
                let mut share = doc! {"_id":token_hash(&super::super::new_sturdy_ref()?),"accountId":&account.account_id,"grainId":&grain,"roleAssignment":selected.assignment,"created":DateTime::now(),"petname":"selected via Powerbox"};
                let (user, _) = self
                    .save_offered_view(tx, &share, &person, &string(&title, "title"))
                    .await?;
                if let Some(user) = user {
                    // Only a new recipient share relies on the displayed role definition.
                    if current_revision.is_none() || current_revision != *revision {
                        return Err(Error::Invalid(
                            "The grain’s permissions have changed. Choose the person again.",
                        ));
                    }
                    share.insert("owner", user);
                    tokens
                        .insert_one(share)
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("powerbox.share_identity"))?;
                }
                let mut until = i64::MAX;
                let permissions = self
                    .effective_permissions(
                        tx,
                        &grain,
                        super::super::shared_links::Principal::Account(target.clone()),
                        width,
                        &mut until,
                    )
                    .await?;
                if !rules.accepts(&permissions) {
                    return Err(Error::Invalid(
                        "This person's permissions do not match the request.",
                    ));
                }
                (
                    doc! {"identity":target},
                    vec![
                        doc! {"permissionsHeld":{"grainId":grain,"accountId":target,"permissions":[]}},
                    ],
                    descriptor(identity::Client::TYPE_ID, |value| {
                        let mut out = value
                            .init_as::<identity::powerbox_tag::Builder>()
                            .init_permissions(permissions.len() as u32);
                        for (i, bit) in permissions.iter().enumerate() {
                            out.set(i as u32, *bit);
                        }
                    })?,
                )
            }
        };
        tokens.insert_one(doc!{"_id":token_hash(token),"owner":owner,"frontendRef":reference,"requirements":requirements,"created":DateTime::now()}).session(tx).await.map_err(storage_error("powerbox.issue_service"))?;
        Ok(descriptor)
    }
}
