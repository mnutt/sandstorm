//! Per-resource coordination shared by application operations and cleanup.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
#[derive(Default)]
pub struct FileJobs(Mutex<HashMap<String, Weak<AsyncMutex<()>>>>);
impl FileJobs {
    fn job(&self, id: &str) -> Arc<AsyncMutex<()>> {
        let mut jobs = self.0.lock().unwrap();
        jobs.retain(|_, job| job.strong_count() > 0);
        if let Some(job) = jobs.get(id).and_then(Weak::upgrade) {
            job
        } else {
            let job = Arc::new(AsyncMutex::new(()));
            jobs.insert(id.into(), Arc::downgrade(&job));
            job
        }
    }
    pub async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        self.job(id).lock_owned().await
    }
    pub fn try_lock(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        self.job(id).try_lock_owned().ok()
    }
}
