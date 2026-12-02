//! Read due work in deadline order. The record ID breaks ties when many jobs
//! share a timestamp and jobs completed on earlier pages disappear.
use super::{
    presentation::millis, storage_error, CleanupPage, Error, Repository, CLEANUP_PAGE_SIZE,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, DateTime, Document};

#[derive(Clone, Copy)]
pub(super) enum DeadlineQueue {
    Backup,
    Powerbox,
    WakeAcquire,
}

impl DeadlineQueue {
    fn collection(self) -> &'static str {
        match self {
            Self::Backup => "rustShellBackups",
            Self::Powerbox => "rustShellPendingPowerboxResults",
            Self::WakeAcquire => "rustShellPendingWakeAcquires",
        }
    }

    fn field(self) -> &'static str {
        match self {
            Self::Backup => "expires",
            Self::Powerbox => "checkAt",
            Self::WakeAcquire => "deadline",
        }
    }

    fn timestamp(self, millis: i64) -> Bson {
        match self {
            Self::Backup => DateTime::from_millis(millis).into(),
            Self::Powerbox | Self::WakeAcquire => millis.into(),
        }
    }

    pub(super) fn filter(self, comparison: &str, cutoff: i64) -> Document {
        let mut range = doc! {(comparison): self.timestamp(cutoff), "$not":{"$type":"array"}};
        let mut filter = doc! {"_id":{"$type":"string"}};
        match self {
            Self::Backup => {
                range.insert("$type", "date");
                filter.extend(live_backup_states());
            }
            Self::Powerbox | Self::WakeAcquire => {
                range.insert("$type", vec!["int", "long"]);
            }
        }
        filter.insert(self.field(), range);
        filter
    }

    pub(super) async fn page(
        self,
        repo: &Repository,
        after: Option<&str>,
        cutoff: i64,
        mut projection: Document,
    ) -> Result<CleanupPage<Document>, Error> {
        let field = self.field();
        let mut filter = self.filter("$lte", cutoff);
        if let Some(after) = after {
            let (timestamp, id) = after.split_once(':').ok_or(Error::Unavailable)?;
            let timestamp = self.timestamp(timestamp.parse().map_err(|_| Error::Unavailable)?);
            filter.insert(
                "$or",
                vec![
                    doc! {(field):{"$gt":&timestamp}},
                    doc! {(field):timestamp,"_id":{"$gt":id}},
                ],
            );
        }
        projection.insert(field, 1);
        projection.insert("_id", 1);
        let jobs: Vec<Document> = repo
            .db
            .collection(self.collection())
            .find(filter)
            .sort(doc! {(field):1,"_id":1})
            .projection(projection)
            .limit(CLEANUP_PAGE_SIZE as i64)
            .await
            .map_err(storage_error("cleanup.deadline_page"))?
            .try_collect()
            .await
            .map_err(storage_error("cleanup.deadline_page"))?;
        let next = if jobs.len() == CLEANUP_PAGE_SIZE {
            let last = &jobs[jobs.len() - 1];
            let timestamp = millis(last.get(field)).ok_or(Error::Unavailable)?;
            let id = last.get_str("_id").map_err(|_| Error::Unavailable)?;
            Some(format!("{timestamp}:{id}"))
        } else {
            None
        };
        Ok(CleanupPage { jobs, next })
    }

    pub(super) async fn next(self, repo: &Repository, cutoff: i64) -> Result<Option<i64>, Error> {
        let field = self.field();
        Ok(repo
            .db
            .collection::<Document>(self.collection())
            .find_one(self.filter("$gt", cutoff))
            .sort(doc! {(field):1,"_id":1})
            .projection(doc! {(field):1,"_id":0})
            .await
            .map_err(storage_error("cleanup.next_deadline"))?
            .and_then(|row| millis(row.get(field))))
    }
}

pub(super) fn live_backup_states() -> Document {
    use super::BackupState::*;
    doc! {"state":{"$in":[Preparing,Ready,AwaitingUpload,Receiving,Uploaded,Restoring]}}
}

#[cfg(test)]
mod tests;
