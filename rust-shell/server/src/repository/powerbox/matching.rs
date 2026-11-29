//! Find visible provider grains and compare their cached descriptors with each query clause.
use super::super::{
    presentation::{at, truth},
    sharing::localized,
    storage_error, Error, Repository,
};
use crate::powerbox::descriptor::{query_tags, value_matches, Tag};
use crate::sandstorm_capnp::grain_capnp::ui_view;
use capnp::traits::HasTypeId;
use mongodb::bson::{doc, Bson, Document};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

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
#[derive(Serialize)]
pub(crate) struct GrainMatches {
    views: Vec<String>,
    hosted: Vec<Vec<String>>,
    #[serde(skip)]
    pub(crate) cards: HashMap<String, Value>,
}
impl Repository {
    pub(crate) async fn powerbox_grains(
        &self,
        login: &str,
        descriptors: &[String],
    ) -> Result<GrainMatches, Error> {
        let account = self.authorize(login).await?;
        let clauses = descriptors
            .iter()
            .map(|s| query_tags(s))
            .collect::<capnp::Result<Vec<_>>>()
            .map_err(|_| Error::Invalid("Invalid Powerbox descriptor."))?;
        let ids: BTreeSet<_> = clauses.iter().flatten().map(|q| q.id.as_str()).collect();
        let views = ids.contains(ui_view::Client::TYPE_ID.to_string().as_str());
        let mut result = GrainMatches {
            cards: HashMap::new(),
            views: Vec::new(),
            hosted: vec![Vec::new(); clauses.len()],
        };
        if ids.is_empty() {
            return Ok(result);
        }
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("powerbox.snapshot"))?;
        let share_filter = doc! {
            "owner.user.accountId": &account.account_id, "objectId":{"$exists":false},
            "frontendRef":{"$exists":false}, "trashed":{"$exists":false},
            "revoked":{"$ne":true}, "suspended":{"$ne":true},
        };
        let shares = self
            .db
            .collection::<Document>("apiTokens")
            .distinct("grainId", share_filter)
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
            let hits = if let Some(Bson::Array(advertised)) = advertised {
                let clauses = clauses.clone();
                // App-defined struct-list matching can be quadratic. Keep that work
                // off the single-threaded RPC executor and stream one grain at a time.
                tokio::task::spawn_blocking(move || {
                    clauses
                        .iter()
                        .enumerate()
                        .filter_map(|(i, query)| {
                            advertised
                                .iter()
                                .filter_map(Bson::as_document)
                                .any(|d| descriptor_matches(query, d))
                                .then_some(i)
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|_| Error::Unavailable)?
            } else {
                Vec::new()
            };
            if !views && hits.is_empty() {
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
            result.cards.insert(
                id.clone(),
                json!({"title":title,"iconSrc":icon,"roles":roles}),
            );
            if views {
                result.views.push(id.clone());
            }
            for index in hits {
                result.hosted[index].push(id.clone());
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
