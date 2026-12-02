//! Administrator-only IP service cards. Discovery and issuance share the same choices.
use super::*;
use crate::powerbox::candidate::Candidate;
use crate::powerbox::descriptor::Clause;
use crate::sandstorm_capnp::ip_capnp::{ip_interface, ip_network};
use capnp::traits::HasTypeId;

pub(super) fn from_root(root: &Document) -> Result<Option<NetworkChoice>, Error> {
    if let Some(value) = at(root, "frontendRef.ipInterface") {
        return match value {
            Bson::Boolean(true) => Ok(Some(NetworkChoice::Interface)),
            _ => Err(Error::GrainUnavailable),
        };
    }
    let Some(value) = at(root, "frontendRef.ipNetwork") else {
        return Ok(None);
    };
    // Pre-encryption IP grants were stored as a boolean.
    if value == &Bson::Boolean(true) {
        return Ok(Some(NetworkChoice::Plain));
    }
    let encryption = value
        .as_document()
        .and_then(|d| d.get_document("encryption").ok())
        .ok_or(Error::GrainUnavailable)?;
    if encryption.len() != 1 {
        return Err(Error::GrainUnavailable);
    }
    match encryption.iter().next() {
        Some((name, Bson::Null)) if name == "none" => Ok(Some(NetworkChoice::Plain)),
        Some((name, Bson::Null)) if name == "tls" => Ok(Some(NetworkChoice::Tls)),
        _ => Err(Error::GrainUnavailable),
    }
}

impl Repository {
    pub(crate) async fn discard_unpublished_network_grant(&self, token: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("apiTokens")
            .delete_one(doc! {"_id":token_hash(token)})
            .await
            .map_err(storage_error("discard unpublished network grant"))?;
        Ok(())
    }

    pub(crate) async fn network_deadline(&self, template: &Document) -> Result<i64, Error> {
        self.grant_deadline(&mut self.gateway_snapshot().await?, template)
            .await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkChoice {
    Interface,
    Plain,
    Tls,
}

impl NetworkChoice {
    pub(crate) fn reference(self) -> Document {
        match self {
            Self::Interface => doc! {"ipInterface":true},
            Self::Plain => doc! {"ipNetwork":{"encryption":{"none":Bson::Null}}},
            Self::Tls => doc! {"ipNetwork":{"encryption":{"tls":Bson::Null}}},
        }
    }

    pub(crate) fn descriptor(self) -> Result<String, Error> {
        if self == Self::Interface {
            return services::descriptor(ip_interface::Client::TYPE_ID, |_| {});
        }
        services::descriptor(ip_network::Client::TYPE_ID, |value| {
            let mut mode = value
                .init_as::<ip_network::powerbox_tag::Builder>()
                .init_encryption();
            match self {
                Self::Tls => mode.set_tls(()),
                _ => mode.set_none(()),
            }
        })
    }

    fn card(self) -> (ServiceChoice, Candidate) {
        let title = match self {
            Self::Interface => "Accept incoming network connections",
            Self::Plain => "Connect to the network",
            Self::Tls => "Connect to the network using TLS",
        };
        (ServiceChoice::Network(self), Candidate::titled(title))
    }
}

fn encryption(bytes: &[u8]) -> capnp::Result<Option<NetworkChoice>> {
    use ip_network::powerbox_tag::encryption::Which;
    let msg = capnp::serialize::read_message(bytes, crate::transport::options())?;
    let tag = msg.get_root::<ip_network::powerbox_tag::Reader>()?;
    if !tag.has_encryption() {
        return Ok(None);
    }
    Ok(Some(match tag.get_encryption()?.which()? {
        Which::None(()) => NetworkChoice::Plain,
        Which::Tls(()) => NetworkChoice::Tls,
    }))
}

pub(super) fn choices(clauses: &[Clause]) -> Result<Vec<(ServiceChoice, Candidate)>, Error> {
    let mut result = Vec::new();
    use crate::powerbox::descriptor::{best_rule, interface_quality};
    if let Some(quality) = interface_quality(clauses, ip_interface::Client::TYPE_ID)? {
        let (choice, mut card) = NetworkChoice::Interface.card();
        card.preferred = quality == Quality::Preferred;
        result.push((choice, card));
    }
    let mut plain = Vec::new();
    let mut tls = Vec::new();
    for clause in clauses
        .iter()
        .filter(|c| c.only(ip_network::Client::TYPE_ID))
    {
        let mut allows_plain = true;
        let mut allows_tls = true;
        for value in clause.tags.iter().filter_map(|t| t.value.as_deref()) {
            match encryption(value).map_err(|_| Error::Invalid("Invalid IP network encryption."))? {
                Some(NetworkChoice::Tls) => allows_plain = false,
                Some(_) => allows_tls = false,
                None => (),
            }
        }
        let specificity = if clause.tags.is_empty() {
            0
        } else if allows_plain && allows_tls {
            1
        } else {
            2
        };
        if allows_plain {
            plain.push((specificity, clause.quality));
        }
        // A request for IpNetwork without encryption selects its legacy default.
        if allows_tls
            && (clause.tags.is_empty() || !allows_plain || clause.quality == Quality::Unacceptable)
        {
            tls.push((specificity, clause.quality));
        }
    }
    for (rules, mode) in [(plain, NetworkChoice::Plain), (tls, NetworkChoice::Tls)] {
        if let Some((_, quality)) = best_rule(&rules, |a, b| a.0 <= b.0, |r| r.1) {
            let (choice, mut card) = mode.card();
            card.preferred = quality == &Quality::Preferred;
            result.push((choice, card));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::powerbox::descriptor::{query_clause, Tag};

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn ip_grant_lifetime_and_udp_bindings() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        tokio::task::LocalSet::new()
            .run_until(tokio::time::timeout(
                std::time::Duration::from_secs(15),
                crate::app_services::network::tests::exercise(repo),
            ))
            .await
            .unwrap();
    }

    #[test]
    fn network_filters_apply_to_each_encryption_mode() {
        let clause = |mode: NetworkChoice| query_clause(&mode.descriptor().unwrap()).unwrap();
        let wildcard = || Clause {
            quality: Quality::Acceptable,
            tags: vec![Tag {
                id: ip_network::Client::TYPE_ID.to_string(),
                value: None,
            }],
        };
        let offered = |clauses: &[Clause]| {
            choices(clauses)
                .unwrap()
                .into_iter()
                .map(|(choice, _)| match choice {
                    ServiceChoice::Network(mode) => mode,
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(offered(&[wildcard()]), [NetworkChoice::Plain]);
        let mut deny_plain = clause(NetworkChoice::Plain);
        deny_plain.quality = Quality::Unacceptable;
        assert_eq!(
            offered(&[wildcard(), clause(NetworkChoice::Tls), deny_plain]),
            [NetworkChoice::Tls]
        );
        let mut deny_all = wildcard();
        deny_all.quality = Quality::Unacceptable;
        assert_eq!(
            offered(&[clause(NetworkChoice::Tls), deny_all]),
            [NetworkChoice::Tls]
        );
        let mut conflicting = clause(NetworkChoice::Tls);
        conflicting.tags.extend(clause(NetworkChoice::Plain).tags);
        assert!(offered(&[conflicting]).is_empty());
    }
}
