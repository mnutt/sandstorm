//! Durable cleanup scans advance over the raw keys before decoding projected work.
use super::{storage_error, Error, Repository};
use futures::TryStreamExt;
use mongodb::bson::{doc, Document};

pub(crate) const CLEANUP_PAGE_SIZE: usize = 32;

pub(crate) struct CleanupPage<T> {
    pub(crate) jobs: Vec<T>,
    pub(crate) next: Option<String>,
}

impl<T> CleanupPage<T> {
    pub(crate) fn filter_map<U>(self, decode: impl FnMut(T) -> Option<U>) -> CleanupPage<U> {
        CleanupPage {
            jobs: self.jobs.into_iter().filter_map(decode).collect(),
            next: self.next,
        }
    }

    pub(crate) fn map<U>(self, convert: impl FnMut(T) -> U) -> CleanupPage<U> {
        CleanupPage {
            jobs: self.jobs.into_iter().map(convert).collect(),
            next: self.next,
        }
    }
}

// Match backend.c++ validateId() for legacy identifiers used as file names.
pub(crate) fn cleanup_backend_id(id: &str) -> bool {
    id.len() >= 8 && !id.starts_with('.') && !id.contains(['/', '\0'])
}

impl Repository {
    pub(crate) async fn cleanup_page(
        &self,
        collection: &str,
        filter: Document,
        projection: Document,
        after: Option<&str>,
    ) -> Result<CleanupPage<Document>, Error> {
        self.indexed_cleanup_page(collection, filter, projection, after, None)
            .await
    }

    pub(crate) async fn indexed_cleanup_page(
        &self,
        collection: &str,
        filter: Document,
        mut projection: Document,
        after: Option<&str>,
        hint: Option<&str>,
    ) -> Result<CleanupPage<Document>, Error> {
        let keys = match after {
            Some(id) => doc! {"_id":{"$gt":id}},
            None => doc! {"_id":{"$type":"string"}},
        };
        projection.insert("_id", 1);
        let collection = self.db.collection::<Document>(collection);
        let query = collection
            .find(doc! {"$and":[filter, keys]})
            .sort(doc! {"_id":1})
            .projection(projection)
            .limit(CLEANUP_PAGE_SIZE as i64);
        let query = if let Some(name) = hint {
            query.hint(mongodb::options::Hint::Name(name.into()))
        } else {
            query
        };
        let jobs: Vec<Document> = query
            .await
            .map_err(storage_error("cleanup.scan"))?
            .try_collect()
            .await
            .map_err(storage_error("cleanup.scan"))?;
        let next = if jobs.len() == CLEANUP_PAGE_SIZE {
            jobs.last()
                .and_then(|row| row.get_str("_id").ok())
                .map(str::to_owned)
        } else {
            None
        };
        Ok(CleanupPage { jobs, next })
    }
}

/// The installer follows broad file changes. Cleanup consumers only need changes
/// to the collections that own their durable obligations.
#[derive(Clone)]
pub(super) struct FileChanges {
    broad: tokio::sync::watch::Sender<bool>,
    queues: std::collections::HashMap<&'static str, tokio::sync::watch::Sender<bool>>,
}

impl Default for FileChanges {
    fn default() -> Self {
        use tokio::sync::watch;
        Self {
            broad: watch::channel(false).0,
            queues: [
                "grains",
                "users",
                "rustShellMaintenance",
                "rustShellPendingGrainDeletes",
                "packages",
                "rustShellBackups",
                "rustShellPendingPowerboxResults",
                "rustShellPendingWakeAcquires",
                "rustShellWakeReleases",
            ]
            .into_iter()
            .map(|name| (name, watch::channel(false).0))
            .collect(),
        }
    }
}

impl FileChanges {
    pub(super) fn notify(&self, collection: Option<&str>, ready: bool) {
        self.broad.send_replace(ready);
        match collection {
            Some(name) => {
                if let Some(signal) = self.queues.get(name) {
                    signal.send_replace(ready);
                }
            }
            None => {
                for signal in self.queues.values() {
                    signal.send_replace(ready);
                }
            }
        }
    }

    pub(super) fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.broad.subscribe()
    }
}

impl Repository {
    pub(crate) fn subscribe_cleanup(&self, collection: &str) -> tokio::sync::watch::Receiver<bool> {
        self.file_changes.queues[collection].subscribe()
    }
}
