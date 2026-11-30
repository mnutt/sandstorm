//! Administrator-only IP service cards. Discovery and issuance share the same choices.
use super::*;
use crate::powerbox::descriptor::Clause;
use crate::sandstorm_capnp::ip_capnp::{ip_interface, ip_network};
use capnp::traits::HasTypeId;
use serde_json::{json, Value};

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
    pub(crate) async fn drop_network(&self, grain: &str, token: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("apiTokens")
            .delete_one(doc! {
                "_id":token_hash(token),
                "$expr":{"$and":[
                    {"$eq":["$owner", {"grain":"$owner.grain"}]},
                    {"$eq":["$owner.grain.grainId", {"$literal":grain}]}
                ]}
            })
            .await
            .map_err(storage_error("network.drop"))?;
        Ok(())
    }
    pub(crate) async fn network_deadline(&self, template: &Document) -> Result<i64, Error> {
        self.grant_deadline(&mut self.gateway_snapshot().await?, template)
            .await
    }

    pub(crate) async fn save_network(
        &self,
        template: Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        // A routing suffix after the usual 256 random bits retains the base64
        // alphabet and the original first 32 bytes used for token-key encryption.
        let secret = format!("{}IpNet", super::super::new_sturdy_ref()?);
        self.save_grant(
            template,
            owner,
            super::super::app_services::GrantSource::Powerbox,
            secret,
        )
        .await
    }

    pub(crate) async fn restore_network(
        &self,
        grain: &str,
        token: &str,
    ) -> Result<(NetworkChoice, Document), Error> {
        let hash = token_hash(token);
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("network.restore"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("network.restore"))?;
            let row = self.sharing_token(&mut tx, &hash).await?;
            let owner = row.get_document("owner").map_err(|_| Error::Forbidden)?;
            if owner.len() != 1 || string(owner, "grain.grainId") != grain || grain.is_empty() {
                return Err(Error::Forbidden);
            }
            let mut first = Vec::new();
            let root = self
                .authorized_object_root(&mut tx, row, &mut first, |_| {})
                .await?
                .ok_or(Error::GrainUnavailable)?;
            let kind = from_root(&root)?.ok_or(Error::GrainUnavailable)?;
            self.consume_powerbox_first_uses(&mut tx, first).await?;
            writes::commit_once_more_if_unknown(&mut tx).await?;
            // Revalidate this saved token and its ancestors on future use and save.
            Ok((kind, doc! {"parentToken":&hash,"requirements":[]}))
        })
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

    fn card(self) -> (ServiceChoice, Value) {
        let title = match self {
            Self::Interface => "Accept incoming network connections",
            Self::Plain => "Connect to the network",
            Self::Tls => "Connect to the network using TLS",
        };
        (ServiceChoice::Network(self), json!({"title":title}))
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

pub(super) fn choices(clauses: &[Clause]) -> Result<Vec<(ServiceChoice, Value)>, Error> {
    let mut result = Vec::new();
    if matching::accepted(
        clauses
            .iter()
            .filter(|c| c.only(ip_interface::Client::TYPE_ID))
            .map(|c| c.quality),
    ) {
        result.push(NetworkChoice::Interface.card());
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
        if allows_plain {
            plain.push(clause.quality);
        }
        // An unconstrained request offers the legacy default. An unconstrained
        // exclusion, however, rules out both network modes.
        if allows_tls && (!allows_plain || clause.quality == Quality::Unacceptable) {
            tls.push(clause.quality);
        }
    }
    if matching::accepted(plain.into_iter()) {
        result.push(NetworkChoice::Plain.card());
    }
    if matching::accepted(tls.into_iter()) {
        result.push(NetworkChoice::Tls.card());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::powerbox::descriptor::{query_clause, Tag};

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
        assert!(offered(&[clause(NetworkChoice::Tls), deny_all]).is_empty());
        let mut conflicting = clause(NetworkChoice::Tls);
        conflicting.tags.extend(clause(NetworkChoice::Plain).tags);
        assert!(offered(&[conflicting]).is_empty());
    }
}
