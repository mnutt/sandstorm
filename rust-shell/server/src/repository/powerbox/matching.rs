//! Page visible providers within an authorized snapshot. Each continuation belongs to one request.
use super::super::{
    presentation::{at, clipped, string, truth},
    sharing::localized,
    storage_error, Error, Repository,
};
use crate::powerbox::candidate::{Candidate, Role};
use crate::powerbox::descriptor::{self, Clause, MatchBudget};
use crate::sandstorm_capnp::{grain_capnp::ui_view, payments_capnp};
use capnp::traits::HasTypeId;
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const PAGE: usize = 32;

#[derive(Clone, Default)]
enum Position {
    #[default]
    Start,
    After(String),
    Done,
}

impl Position {
    fn filter(&self, field: &str, selector: &mut Document) {
        if let Self::After(last) = self {
            selector.insert(field, doc! {"$gt":last});
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CandidateCursor {
    first_page_read: bool,
    people: Position,
    owned: Position,
    received: Position,
}
impl CandidateCursor {
    pub(crate) fn has_more(&self) -> bool {
        !matches!(
            (&self.people, &self.owned, &self.received),
            (Position::Done, Position::Done, Position::Done)
        )
    }
}

#[derive(Default)]
pub(crate) struct GrainMatches {
    pub(crate) http: Vec<(super::HttpChoice, Candidate)>,
    pub(crate) services: Vec<(super::ServiceChoice, Candidate)>,
    pub(crate) cards: Vec<(String, Candidate)>,
    pub(crate) view_revisions: HashMap<String, ([u8; 32], String)>,
    pub(crate) email: Option<(super::EmailQuery, super::EmailChoices)>,
    pub(crate) payment_source: bool,
    pub(crate) payment_acceptor: bool,
    pub(crate) prefer_payment_acceptor: bool,
}
fn projection() -> Document {
    doc! {"userId":1,"title":1,"packageId":1,"packageSalt":1,"rustUpgradeGeneration":1,
    "cachedViewInfo.matchRequests":1,"cachedViewInfo.roles":1,"cachedViewInfo.permissions":1}
}

fn end_page(rows: &mut Vec<Document>, limit: usize, field: &str) -> Result<Position, Error> {
    if rows.len() <= limit {
        return Ok(Position::Done);
    }
    rows.pop();
    Ok(Position::After(
        rows.last()
            .and_then(|row| row.get_str(field).ok())
            .ok_or(Error::GrainUnavailable)?
            .to_owned(),
    ))
}

impl Repository {
    #[cfg(test)]
    pub(crate) async fn powerbox_grains(
        &self,
        login: &str,
        requesters: &[String],
        descriptors: &[String],
    ) -> Result<GrainMatches, Error> {
        let clauses = Arc::new(descriptor::parse_query(descriptors).await?);
        let (matches, _) = self
            .powerbox_page(
                login,
                requesters,
                clauses,
                &CandidateCursor::default(),
                Arc::new(AtomicBool::new(false)),
            )
            .await?;
        Ok(matches)
    }

    pub(crate) async fn powerbox_page(
        &self,
        login: &str,
        requesters: &[String],
        clauses: Arc<Vec<Clause>>,
        previous: &CandidateCursor,
        cancel: Arc<AtomicBool>,
    ) -> Result<(GrainMatches, CandidateCursor), Error> {
        let account = self.authorize(login).await?;
        let mut cursor = previous.clone();
        let mut result = GrainMatches::default();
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
        if !cursor.first_page_read {
            result.http = self.http_choices(&mut tx, &clauses).await?;
            if let Some(query) = super::EmailQuery::parse(&clauses)? {
                let choices = self.email_choices(&mut tx, &account, &query).await?;
                result.email = Some((query, choices));
            }
            result.payment_source = self.billing_enabled
                && descriptor::interface_quality(
                    &clauses,
                    payments_capnp::payment_source::Client::TYPE_ID,
                )?
                .is_some();
            if self.billing_enabled && account.user.get_bool("isAdmin").unwrap_or(false) {
                let quality = descriptor::interface_quality(
                    &clauses,
                    payments_capnp::payment_acceptor::Client::TYPE_ID,
                )?;
                result.payment_acceptor = quality.is_some();
                result.prefer_payment_acceptor = quality == Some(super::Quality::Preferred);
            }
            cursor.first_page_read = true;
        }
        if !matches!(cursor.people, Position::Done) {
            let after = match &cursor.people {
                Position::After(id) => Some(id.as_str()),
                _ => None,
            };
            let (cards, after) = self
                .service_choices(&mut tx, login, requesters, &account, &clauses, after)
                .await?;
            result.services = cards;
            cursor.people = after.map_or(Position::Done, Position::After);
        }
        let mut filter = doc! {"trashed":{"$exists":false},"suspended":{"$ne":true}};
        if clauses.is_empty() {
            cursor.owned = Position::Done;
            cursor.received = Position::Done;
        } else if !clauses.iter().any(|c| c.tags.is_empty())
            && !descriptor::may_match_interface(&clauses, ui_view::Client::TYPE_ID)
        {
            let ids: BTreeSet<_> = clauses
                .iter()
                .flat_map(|c| &c.tags)
                .map(|t| t.id.as_str())
                .collect();
            filter.insert(
                "cachedViewInfo.matchRequests.tags.id",
                doc! {"$in":ids.into_iter().collect::<Vec<_>>()},
            );
        }
        let grains = self.db.collection::<Document>("grains");
        let mut batch = Vec::new();
        if !matches!(cursor.owned, Position::Done) {
            let mut owned = filter.clone();
            owned.insert("userId", &account.account_id);
            cursor.owned.filter("_id", &mut owned);
            batch = grains
                .find(owned)
                .sort(doc! {"_id":1})
                .limit((PAGE + 1) as i64)
                .projection(projection())
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.owned"))?
                .stream(&mut tx)
                .try_collect()
                .await
                .map_err(storage_error("powerbox.owned"))?;
            cursor.owned = end_page(&mut batch, PAGE, "_id")?;
        }
        let remaining = PAGE - batch.len();
        if remaining > 0 && !matches!(cursor.received, Position::Done) {
            let mut grants = super::visible_view_grants(&account.account_id);
            grants.insert("grainId", doc! {"$type":"string"});
            cursor.received.filter("grainId", &mut grants);
            let mut ids: Vec<Document> = self
                .db
                .collection::<Document>("apiTokens")
                .find(grants)
                .sort(doc! {"grainId":1})
                .limit((remaining + 1) as i64)
                .projection(doc! {"_id":0,"grainId":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.shared_ids"))?
                .stream(&mut tx)
                .try_collect()
                .await
                .map_err(storage_error("powerbox.shared_ids"))?;
            cursor.received = end_page(&mut ids, remaining, "grainId")?;
            if !ids.is_empty() {
                let ids: Vec<_> = ids
                    .iter()
                    .filter_map(|row| row.get_str("grainId").ok())
                    .collect();
                filter.insert("_id", doc! {"$in":ids});
                filter.insert("userId", doc! {"$ne":&account.account_id});
                let mut rows = grains
                    .find(filter)
                    .sort(doc! {"_id":1})
                    .projection(projection())
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("powerbox.shared"))?;
                while let Some(row) = rows
                    .next(&mut tx)
                    .await
                    .transpose()
                    .map_err(storage_error("powerbox.shared"))?
                {
                    batch.push(row);
                }
            }
        }
        self.match_grain_batch(
            &mut tx,
            &account.account_id,
            clauses,
            batch,
            cancel,
            &mut result,
        )
        .await?;
        Ok((result, cursor))
    }

    async fn match_grain_batch(
        &self,
        tx: &mut ClientSession,
        account: &str,
        clauses: Arc<Vec<Clause>>,
        batch: Vec<Document>,
        cancel: Arc<AtomicBool>,
        result: &mut GrainMatches,
    ) -> Result<(), Error> {
        if batch.is_empty() {
            return Ok(());
        }
        let package_ids: BTreeSet<_> = batch
            .iter()
            .filter(|g| g.get_str("userId").ok() == Some(account))
            .filter_map(|g| g.get_str("packageId").ok())
            .collect();
        let mut icons = HashMap::new();
        if !package_ids.is_empty() {
            let mut packages = self
                .db
                .collection::<Document>("packages")
                .find(doc! {"_id":{"$in":package_ids.into_iter().collect::<Vec<_>>()}})
                .projection(doc! {"appId":1,"manifest.metadata.icons":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.icons"))?;
            while let Some(pkg) = packages
                .next(&mut *tx)
                .await
                .transpose()
                .map_err(storage_error("powerbox.icons"))?
            {
                icons.insert(string(&pkg, "_id"), self.package_icon(Some(&pkg), false));
            }
        }
        let mut candidates = Vec::new();
        for grain in batch {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::GrainUnavailable);
            }
            let (title, icon) = if grain.get_str("userId").ok() == Some(account) {
                (
                    clipped(&string(&grain, "title"), 256, "Untitled grain"),
                    icons
                        .get(&string(&grain, "packageId"))
                        .cloned()
                        .unwrap_or_default(),
                )
            } else {
                match Box::pin(self.account_grain_display(tx, account, &grain)).await {
                    Ok((title, _, icon)) => (title, icon),
                    Err(Error::GrainUnavailable) => continue,
                    Err(error) => return Err(error),
                }
            };
            candidates.push((grain, title, icon));
        }
        let cards = tokio::task::spawn_blocking(move || {
            let mut budget = MatchBudget::new(cancel);
            let mut cards = Vec::new();
            for (grain, title, icon) in candidates {
                let advertised = at(&grain, "cachedViewInfo.matchRequests")
                    .and_then(Bson::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let (view, hosted) =
                    descriptor::grain_quality(&clauses, &title, advertised, &mut budget)?;
                if view.is_none() && hosted.is_none() {
                    continue;
                }
                let roles = at(&grain, "cachedViewInfo.roles")
                    .and_then(Bson::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .filter_map(|(i, role)| {
                        let role = role.as_document()?;
                        (!truth(role.get("obsolete"))).then(|| Role {
                            key: i.to_string(),
                            title: localized(role.get("title"), ""),
                        })
                    })
                    .collect::<Vec<_>>();
                let preferred = [view, hosted].contains(&Some(super::Quality::Preferred));
                let revision = view
                    .map(|_| Repository::powerbox_view_revision(&grain))
                    .transpose()?;
                let card = Candidate {
                    title: title.clone(),
                    icon_src: icon,
                    roles,
                    ui_view: view.is_some(),
                    hosted_object: hosted.is_some(),
                    preferred,
                    ..Candidate::default()
                };
                cards.push((string(&grain, "_id"), card, revision.map(|r| (r, title))));
            }
            Ok::<_, Error>(cards)
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        for (id, card, revision) in cards {
            if let Some(revision) = revision {
                result.view_revisions.insert(id.clone(), revision);
            }
            result.cards.push((id, card));
        }
        Ok(())
    }

    pub(in crate::repository) async fn matches_hosted_request(
        descriptors: &[String],
        advertised: Vec<Bson>,
    ) -> Result<bool, Error> {
        let clauses = descriptor::parse_query(descriptors).await?;
        let stop = crate::powerbox::catalog::StopMatching::default();
        let flag = stop.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut budget = MatchBudget::new(flag);
            Ok(
                descriptor::grain_quality(&clauses, "", &advertised, &mut budget)?
                    .1
                    .is_some(),
            )
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}

#[cfg(test)]
mod tests;
