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
    bson::{doc, Bson, DateTime, Document},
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
    After(String, Option<DateTime>),
    Done,
}

impl Position {
    fn filter(&self, field: &str, selector: &mut Document) {
        if let Self::After(last, used) = self {
            // Mongo sorts dates before null/missing in descending order.
            let mut after = vec![doc! {"lastUsed":used, (field):{"$gt":last}}];
            if let Some(date) = used {
                after.push(doc! {"lastUsed":{"$lt":date}});
                after.push(doc! {"lastUsed":Bson::Null});
            }
            selector.insert("$or", after);
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CandidateCursor {
    first_page_read: bool,
    people: Position,
    grains: Position,
}
impl CandidateCursor {
    pub(crate) fn has_more(&self) -> bool {
        !matches!(
            (&self.people, &self.grains),
            (Position::Done, Position::Done)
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
    doc! {"lastUsed":1,"userId":1,"title":1,"packageId":1,"packageSalt":1,"rustUpgradeGeneration":1,
    "cachedViewInfo.matchRequests":1,"cachedViewInfo.roles":1,"cachedViewInfo.permissions":1}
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
                Position::After(id, _) => Some(id.as_str()),
                _ => None,
            };
            let (cards, after) = self
                .service_choices(&mut tx, login, requesters, &account, &clauses, after)
                .await?;
            result.services = cards;
            cursor.people = after.map_or(Position::Done, |id| Position::After(id, None));
        }
        let mut filter = doc! {"trashed":{"$exists":false},"suspended":{"$ne":true}};
        if clauses.is_empty() {
            cursor.grains = Position::Done;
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
        if matches!(cursor.grains, Position::Done) {
            return Ok((result, cursor));
        }
        // Merge the two sorted sources before matching. Use the recipient's
        // own last use for shared grains, never the owner's activity.
        let grains = self.db.collection::<Document>("grains");
        let mut owned = filter.clone();
        owned.insert("userId", &account.account_id);
        cursor.grains.filter("_id", &mut owned);
        let owned = grains
            .find(owned)
            .sort(doc! {"lastUsed":-1,"_id":1})
            .limit((PAGE + 1) as i64)
            .projection(projection())
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.owned"))?
            .stream(&mut tx)
            .try_collect::<Vec<Document>>()
            .await
            .map_err(storage_error("powerbox.owned"))?;
        let mut grants = super::visible_view_grants(&account.account_id);
        grants.insert("grainId", doc! {"$type":"string"});
        cursor.grains.filter("grainId", &mut grants);
        let received = self
            .db
            .collection::<Document>("apiTokens")
            .find(grants)
            .sort(doc! {"lastUsed":-1,"grainId":1})
            .limit((PAGE + 1) as i64)
            .projection(doc! {"grainId":1,"lastUsed":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("powerbox.shared_ids"))?
            .stream(&mut tx)
            .try_collect::<Vec<Document>>()
            .await
            .map_err(storage_error("powerbox.shared_ids"))?;
        let mut rows = Vec::new();
        let mut by_id = HashMap::new();
        for grain in owned {
            let id = string(&grain, "_id");
            rows.push((
                std::cmp::Reverse(grain.get_datetime("lastUsed").ok().copied()),
                id.clone(),
                true,
            ));
            by_id.insert(id, grain);
        }
        for grant in received {
            rows.push((
                std::cmp::Reverse(grant.get_datetime("lastUsed").ok().copied()),
                string(&grant, "grainId"),
                false,
            ));
        }
        rows.sort_unstable();
        cursor.grains = if rows.len() > PAGE {
            rows.truncate(PAGE);
            let (date, id, _) = &rows[PAGE - 1];
            Position::After(id.clone(), date.0)
        } else {
            Position::Done
        };
        let ids: Vec<_> = rows.iter().filter(|row| !row.2).map(|row| &row.1).collect();
        if !ids.is_empty() {
            filter.insert("_id", doc! {"$in":ids});
            filter.insert("userId", doc! {"$ne":&account.account_id});
            let mut shared = grains
                .find(filter)
                .projection(projection())
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.shared"))?;
            while let Some(row) = shared
                .next(&mut tx)
                .await
                .transpose()
                .map_err(storage_error("powerbox.shared"))?
            {
                by_id.insert(string(&row, "_id"), row);
            }
        }
        let batch = rows
            .into_iter()
            .filter_map(|(_, id, _)| by_id.remove(&id))
            .collect();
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
        let mut packages_by_id = HashMap::new();
        if !package_ids.is_empty() {
            let mut packages = self
                .db
                .collection::<Document>("packages")
                .find(doc! {"_id":{"$in":package_ids.into_iter().collect::<Vec<_>>()}})
                .projection(
                    doc! {"appId":1,"manifest.metadata.icons":1,"manifest.appTitle.defaultText":1},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.icons"))?;
            while let Some(pkg) = packages
                .next(&mut *tx)
                .await
                .transpose()
                .map_err(storage_error("powerbox.icons"))?
            {
                packages_by_id.insert(
                    string(&pkg, "_id"),
                    (
                        self.package_icon(Some(&pkg), false),
                        clipped(&string(&pkg, "manifest.appTitle.defaultText"), 160, ""),
                    ),
                );
            }
        }
        let mut candidates = Vec::new();
        for grain in batch {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::GrainUnavailable);
            }
            let (title, (icon, app_title)) = if grain.get_str("userId").ok() == Some(account) {
                (
                    clipped(&string(&grain, "title"), 256, "Untitled grain"),
                    packages_by_id
                        .get(&string(&grain, "packageId"))
                        .cloned()
                        .unwrap_or_default(),
                )
            } else {
                match Box::pin(self.recipient_grain_display(tx, account, &grain)).await {
                    Ok((title, _, icon, app)) => (title, (icon, app)),
                    Err(Error::GrainUnavailable) => continue,
                    Err(error) => return Err(error),
                }
            };
            candidates.push((grain, title, icon, app_title));
        }
        let cards = tokio::task::spawn_blocking(move || {
            let mut budget = MatchBudget::new(cancel);
            let mut cards = Vec::new();
            for (grain, title, icon, app_title) in candidates {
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
                    app_title,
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

    pub(in crate::repository) async fn hosted_request_info(
        descriptors: &[String],
        clauses: Arc<Vec<Clause>>,
        advertised: Vec<Bson>,
    ) -> Result<Vec<String>, Error> {
        let stop = crate::powerbox::catalog::StopMatching::default();
        let flag = stop.0.clone();
        let indices = tokio::task::spawn_blocking(move || {
            descriptor::hosted_request_indices(&clauses, &advertised, &mut MatchBudget::new(flag))
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        Ok(indices
            .into_iter()
            .map(|i| descriptors[i].clone())
            .collect())
    }
}

#[cfg(test)]
mod tests;
