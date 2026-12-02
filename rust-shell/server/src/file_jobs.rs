//! Per-resource coordination shared by application operations and cleanup.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

#[derive(Default)]
pub struct FileJobs(Arc<Mutex<HashMap<String, Job>>>);

#[derive(Default)]
struct Job {
    mutex: Arc<AsyncMutex<()>>,
    users: usize,
}

struct Registration {
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    id: String,
}

pub struct FileJobGuard {
    // Unlock before retiring the key, so a successor always uses the same mutex
    // while another caller owns or is waiting for it.
    _guard: OwnedMutexGuard<()>,
    _registration: Registration,
}

impl FileJobs {
    fn register(&self, id: &str) -> (Registration, Arc<AsyncMutex<()>>) {
        let mut jobs = self.0.lock().unwrap();
        let job = jobs.entry(id.to_owned()).or_default();
        job.users += 1;
        (
            Registration {
                jobs: self.0.clone(),
                id: id.to_owned(),
            },
            job.mutex.clone(),
        )
    }

    pub async fn lock(&self, id: &str) -> FileJobGuard {
        let (registration, mutex) = self.register(id);
        FileJobGuard {
            _guard: mutex.lock_owned().await,
            _registration: registration,
        }
    }

    pub fn try_lock(&self, id: &str) -> Option<FileJobGuard> {
        let (registration, mutex) = self.register(id);
        Some(FileJobGuard {
            _guard: mutex.try_lock_owned().ok()?,
            _registration: registration,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut jobs = self.jobs.lock().unwrap();
        let job = jobs.get_mut(&self.id).unwrap();
        job.users -= 1;
        if job.users == 0 {
            jobs.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{poll, FutureExt};

    #[tokio::test]
    async fn keys_retire_after_the_last_holder_or_waiter() {
        let jobs = FileJobs::default();
        let first = jobs.lock("backup").await;
        let other = jobs.try_lock("grain").unwrap();
        let mut waiter = jobs.lock("backup").boxed();
        assert!(poll!(&mut waiter).is_pending());
        assert!(jobs.try_lock("backup").is_none());
        drop(first);
        assert_eq!(jobs.0.lock().unwrap().len(), 2);
        let second = waiter.await;
        let mut cancelled = jobs.lock("backup").boxed();
        assert!(poll!(&mut cancelled).is_pending());
        drop(cancelled);
        assert!(jobs.try_lock("backup").is_none());
        drop(second);
        assert_eq!(jobs.0.lock().unwrap().len(), 1);
        drop(other);
        assert!(jobs.0.lock().unwrap().is_empty());
    }
}
