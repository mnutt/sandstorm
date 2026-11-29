//! Find visible provider grains and compare their cached descriptors with each query clause.
use super::super::{
    presentation::{at, truth},
    sharing::localized,
    storage_error, Error, Repository,
};
use crate::powerbox::descriptor::{query_clause, value_matches, Tag};
use crate::sandstorm_capnp::grain_capnp::ui_view;
use crate::sandstorm_capnp::{ip_capnp, payments_capnp};
use capnp::traits::HasTypeId;
use mongodb::bson::{doc, Bson, Document};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn descriptor_matches(query: &[Tag], descriptor: &Document) -> bool {
    let Ok(tags) = descriptor.get_array("tags") else {
        return false;
    };
    !query.is_empty()
        && query.iter().all(|q| {
            tags.iter().filter_map(Bson::as_document).any(|tag| {
                tag.get_str("id").ok() == Some(&q.id)
                    && match (q.value.as_ref(), tag.get("value")) {
                        (_, None | Some(Bson::Null)) | (None, _) => true,
                        (Some(query), Some(Bson::Binary(candidate))) => {
                            value_matches(query, &candidate.bytes).unwrap_or(false)
                        }
                        _ => false,
                    }
            })
        })
}
// Frontend-reference query handlers registered by the shell, including the
// optional payments module. A registry card must satisfy every tag in a clause.
fn registry_clause(tags: &[Tag]) -> bool {
    const TYPES: &[u64] = &[
        ip_capnp::ip_network::Client::TYPE_ID,
        ip_capnp::ip_interface::Client::TYPE_ID,
        payments_capnp::payment_source::Client::TYPE_ID,
        payments_capnp::payment_acceptor::Client::TYPE_ID,
    ];
    !tags.is_empty()
        && tags
            .iter()
            .all(|tag| tag.id.parse::<u64>().is_ok_and(|id| TYPES.contains(&id)))
}

pub(super) fn accepted(qualities: impl Iterator<Item = super::Quality>) -> bool {
    let mut matched = false;
    for quality in qualities {
        if quality == super::Quality::Unacceptable {
            return false;
        }
        matched = true;
    }
    matched
}

pub(crate) struct GrainMatches {
    pub(crate) http: Vec<(super::HttpChoice, Value)>,
    pub(crate) services: Vec<(super::ServiceChoice, Value)>,
    pub(crate) cards: Vec<(String, Value)>,
    pub(crate) email: Option<(super::EmailQuery, super::EmailChoices)>,
    pub(crate) registry_query: Vec<String>,
}
impl Repository {
    pub(crate) async fn powerbox_grains(
        &self,
        login: &str,
        requesters: &[String],
        descriptors: &[String],
    ) -> Result<GrainMatches, Error> {
        let account = self.authorize(login).await?;
        let clauses = descriptors
            .iter()
            .map(|s| query_clause(s))
            .collect::<capnp::Result<Vec<_>>>()
            .map_err(|_| Error::Invalid("Invalid Powerbox descriptor."))?;
        let ids: BTreeSet<_> = clauses
            .iter()
            .flat_map(|c| c.tags.iter())
            .map(|t| t.id.as_str())
            .collect();
        let views = accepted(
            clauses
                .iter()
                .filter(|c| c.only(ui_view::Client::TYPE_ID))
                .map(|c| c.quality),
        );
        let mut result = GrainMatches {
            http: Vec::new(),
            services: Vec::new(),
            email: None,
            cards: Vec::new(),
            registry_query: descriptors
                .iter()
                .zip(&clauses)
                .filter(|(_, c)| registry_clause(&c.tags))
                .map(|(d, _)| d.clone())
                .collect(),
        };
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("powerbox.snapshot"))?;
        for lease in requesters {
            Box::pin(self.sharing_context(&mut tx, login, lease, &account.account_id, doc! {}))
                .await?;
        }
        result.services = self
            .service_choices(&mut tx, login, requesters, &account, &clauses)
            .await?;
        result.http = self.http_choices(&mut tx, &clauses).await?;
        if let Some(query) = super::EmailQuery::parse(&clauses)? {
            let choices = self.email_choices(&mut tx, &account, &query).await?;
            result.email = Some((query, choices));
        }
        if ids.is_empty() {
            return Ok(result);
        }
        let shares = self
            .db
            .collection::<Document>("apiTokens")
            .distinct("grainId", super::visible_view_grants(&account.account_id))
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.shared_grains"))?;
        let mut filter = doc! {"$or":[{"userId":&account.account_id},{"_id":{"$in":shares}}],"trashed":{"$exists":false},"suspended":{"$ne":true}};
        if !views {
            filter.insert(
                "cachedViewInfo.matchRequests.tags.id",
                doc! {"$in":ids.into_iter().collect::<Vec<_>>()},
            );
        }
        let clauses = std::sync::Arc::new(clauses);
        let mut cursor = self
            .db
            .collection::<Document>("grains")
            .find(filter)
            .projection(doc! {"userId":1,"title":1,"packageId":1,"cachedViewInfo.matchRequests":1,"cachedViewInfo.roles":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.grains"))?;
        while let Some(mut grain) = cursor
            .next(&mut tx)
            .await
            .transpose()
            .map_err(storage_error("powerbox.grain"))?
        {
            let id = grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
            let id = id.to_owned();
            let advertised = grain
                .get_document_mut("cachedViewInfo")
                .ok()
                .and_then(|info| info.remove("matchRequests"));
            let hosted = if let Some(Bson::Array(advertised)) = advertised {
                let clauses = clauses.clone();
                // App-defined struct-list matching can be quadratic.
                tokio::task::spawn_blocking(move || {
                    advertised.iter().filter_map(Bson::as_document).any(|d| {
                        accepted(
                            clauses
                                .iter()
                                .filter(|c| descriptor_matches(&c.tags, d))
                                .map(|c| c.quality),
                        )
                    })
                })
                .await
                .map_err(|_| Error::Unavailable)?
            } else {
                false
            };
            if !views && !hosted {
                continue;
            }
            let (title, _, icon) = match self
                .account_grain_display(&mut tx, &account.account_id, &grain)
                .await
            {
                Ok(card) => card,
                Err(Error::GrainUnavailable) => continue,
                Err(error) => return Err(error),
            };
            let roles = at(&grain, "cachedViewInfo.roles")
                .and_then(Bson::as_array)
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(i, r)| {
                    let role = r.as_document()?;
                    (!truth(role.get("obsolete"))).then(
                        || json!({"key":i.to_string(),"title":localized(role.get("title"),"")}),
                    )
                })
                .collect::<Vec<_>>();
            result.cards.push((id,json!({"title":title,"iconSrc":icon,"roles":roles,"uiView":views,"hostedObject":hosted})));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::powerbox::descriptor::query_tags;

    #[test]
    fn sample_queries_match_exact_values_and_wildcards() {
        let foo = query_tags("EAlQAQEAABEBF1EEAQH_y9-dR8kYld8AUAEBAXsRASIHZm9v").unwrap();
        let bar = query_tags("EAlQAQEAABEBF1EEAQH_y9-dR8kYld8AUAEBAXsRASIHYmFy").unwrap();
        let wildcard = query_tags("EAhQAQEAABEBF1EEAQH_y9-dR8kYld8AUAEBAXsAAA").unwrap();
        let tag = &foo[0];
        let value = Bson::Binary(mongodb::bson::Binary {
            subtype: mongodb::bson::spec::BinarySubtype::Generic,
            bytes: tag.value.clone().unwrap(),
        });
        let descriptor = doc! {"tags":[{"id":&tag.id,"value":value}]};
        assert!(descriptor_matches(&foo, &descriptor));
        assert!(descriptor_matches(&wildcard, &descriptor));
        assert!(!descriptor_matches(&bar, &descriptor));
        assert!(!descriptor_matches(&foo, &doc! {"tags":[{"id":"other"}]}));
        assert!(!descriptor_matches(
            &foo,
            &doc! {"tags":[{"id":&tag.id,"value":"broken"}]}
        ));
    }
}
