//! The request owns both its pagination position and the authority behind every card key.
use super::candidate::{Candidate, Choices};
use super::{closed, descriptor::Clause, Request};
use crate::repository::{CandidateCursor, GrainMatches, ServiceChoice};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone)]
pub(super) struct OfferedView {
    pub target: String,
    pub title: String,
    pub revision: [u8; 32],
}

#[derive(Default)]
pub(super) struct Catalog {
    pub cursor: CandidateCursor,
    pub clauses: Arc<Vec<Clause>>,
    pub services: HashMap<String, ServiceChoice>,
    pub hosted: HashMap<String, String>,
    pub views: HashMap<String, OfferedView>,
    seen_grains: HashSet<String>,
    page: Vec<Candidate>,
}

impl Catalog {
    pub fn append(
        &mut self,
        matches: &mut GrainMatches,
        cursor: CandidateCursor,
        initial: Vec<Candidate>,
    ) {
        self.cursor = cursor;
        self.page = initial;
        for (choice, mut card) in matches.services.drain(..) {
            let key = format!("service-{}", self.services.len());
            card.key = key.clone();
            self.services.insert(key, choice);
            self.page.push(card);
        }
        for (id, mut card) in matches.cards.drain(..) {
            if !self.seen_grains.insert(id.clone()) {
                continue;
            }
            let key = format!("grain-{}", self.seen_grains.len() - 1);
            if let Some((revision, title)) = matches.view_revisions.remove(&id) {
                self.views.insert(
                    key.clone(),
                    OfferedView {
                        target: id.clone(),
                        title,
                        revision,
                    },
                );
            }
            if card.hosted_object {
                self.hosted.insert(key.clone(), id);
            }
            card.key = key.clone();
            self.page.push(card);
        }
    }

    pub fn reply(&mut self, legacy: bool) -> Choices {
        let rows = std::mem::take(&mut self.page);
        Choices {
            candidates: rows,
            legacy,
            limited: false,
            has_more: self.cursor.has_more(),
        }
    }
}

#[derive(Default)]
pub(crate) struct StopMatching(pub(crate) Arc<AtomicBool>);
impl Drop for StopMatching {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Request {
    pub(super) async fn page(
        &self,
    ) -> Result<(GrainMatches, CandidateCursor), crate::application_error::Error> {
        self.check_live()?;
        let session = self.grain.session();
        let repo = session.repository.as_ref().ok_or_else(closed)?;
        let (clauses, cursor) = {
            let catalog = self.catalog.borrow();
            (catalog.clauses.clone(), catalog.cursor.clone())
        };
        let stop = StopMatching(Arc::new(AtomicBool::new(false)));
        tokio::select! {
            biased;
            _ = self.page_cancel.cancelled() => Err(closed()),
            _ = tokio::time::sleep_until(self.expires) => Err(closed()),
            result = repo.powerbox_page(&session.token,&self.requesters,clauses,&cursor,stop.0.clone()) => Ok(result?),
        }
    }

    pub(super) async fn next_candidates(&self) -> Result<Choices, crate::application_error::Error> {
        self.check_live()?;
        let _page = self.page_lock.try_lock().map_err(|_| {
            (
                axum::http::StatusCode::CONFLICT,
                "Candidate page already loading.".into(),
            )
        })?;
        {
            let mut catalog = self.catalog.borrow_mut();
            if !catalog.cursor.has_more() {
                return Ok(catalog.reply(false));
            }
        }
        let (mut matches, cursor) = self.page().await?;
        self.check_live()?;
        let mut catalog = self.catalog.borrow_mut();
        catalog.append(&mut matches, cursor, Vec::new());
        Ok(catalog.reply(false))
    }
}
