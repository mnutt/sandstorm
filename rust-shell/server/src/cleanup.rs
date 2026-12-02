//! Durable cleanup orchestration. Storage and backend adapters know nothing
//! about each other; independent jobs cannot hold up unrelated file cleanup.
use crate::{
    backend::Backend, domain::PendingGrainDeletion, file_jobs::FileJobs, repository::Repository,
};
use futures::{stream, Future, Stream, StreamExt};
use std::{sync::Arc, time::Duration};

mod file_queues;

#[derive(Debug)]
pub enum Error {
    Storage(crate::repository::Error),
    Backend(crate::backend::Error),
    Busy,
}
impl From<crate::repository::Error> for Error {
    fn from(error: crate::repository::Error) -> Self {
        Self::Storage(error)
    }
}
impl From<crate::backend::Error> for Error {
    fn from(error: crate::backend::Error) -> Self {
        Self::Backend(error)
    }
}
pub async fn release_wake(
    repo: &Repository,
    backend: &Backend,
    wake: &crate::repository::WakeLock,
) -> Result<(), Error> {
    finish_wake(repo, backend, wake, false).await
}

async fn finish_wake(
    repo: &Repository,
    backend: &Backend,
    wake: &crate::repository::WakeLock,
    cancel: bool,
) -> Result<(), Error> {
    // Replaying this RPC is safe: the supervisor matches both ID and token, and drops once.
    backend
        .connect()
        .await?
        .finish_wake_lock(&wake.grain, wake.id, &wake.token, cancel)
        .await?;
    repo.acknowledge_wake_release(wake, cancel).await?;
    Ok(())
}

pub async fn recover_grain_creation(
    repo: &Repository,
    backend: &Backend,
    job: &PendingGrainDeletion,
) -> Result<(), Error> {
    let _hold = backend
        .try_hold_creation(&job.grain_id)
        .await?
        .ok_or(Error::Busy)?;
    repo.abandon_grain_creation(&job.grain_id, &job.owner_id)
        .await?;
    Ok(())
}

pub async fn delete_grain(
    repo: &Repository,
    backend: &Backend,
    job: &PendingGrainDeletion,
) -> Result<(), Error> {
    backend.delete_grain(&job.owner_id, &job.grain_id).await?;
    repo.finish_grain_delete(job).await?;
    Ok(())
}
pub async fn shutdown_upgraded_grain(
    repo: &Repository,
    backend: &Backend,
    job: &crate::repository::UpgradeShutdown,
) -> Result<(), Error> {
    let mut connection = backend.connect().await?;
    let target = connection
        .pin_grain_shutdown(&job.grain, job.generation)
        .await?;
    // Another worker may have finished during the lookup. The marker gates
    // fresh launches, and the pinned capability cannot follow a replacement.
    if repo.upgrade_pending(job).await? {
        if let Some(target) = target {
            connection.stop_pinned_grain(target).await?;
        }
        repo.finish_upgrade_shutdown(job).await?;
    }
    Ok(())
}

async fn delete_backup(
    repo: &Repository,
    backend: &Backend,
    files: &FileJobs,
    id: &str,
) -> Result<(), Error> {
    let _guard = files.try_lock(id).ok_or(Error::Busy)?;
    if let Some(plan) = repo.restore_cleanup_target(id).await? {
        backend.delete_grain(&plan.owner_id, &plan.grain_id).await?;
    }
    backend.delete_backup(id).await?;
    repo.finish_backup_cleanup(id).await?;
    Ok(())
}
pub async fn run(repo: Arc<Repository>, backend: Backend, files: Arc<FileJobs>) {
    tokio::join!(
        run_wake_releases(&repo, &backend),
        file_queues::run(repo.clone(), backend.clone(), files),
    );
}

const WAKE_CONCURRENCY: usize = 4;

async fn run_wake_releases(repo: &Repository, backend: &Backend) {
    let mut changes = repo.subscribe_cleanup("rustShellWakeReleases");
    loop {
        changes.borrow_and_update();
        let scan_failed = std::cell::Cell::new(false);
        let pages = stream::unfold(Some(None::<String>), |cursor| {
            let scan_failed = &scan_failed;
            async move {
                let after = cursor?;
                match repo.wake_release_page(after.as_deref()).await {
                    Ok(page) => Some((stream::iter(page.jobs), page.next.map(Some))),
                    Err(error) => {
                        eprintln!("Rust shell wake release scan: {error}");
                        scan_failed.set(true);
                        None
                    }
                }
            }
        });
        let attempts = pages
            .flatten()
            .map(|job| async move { finish_wake(repo, backend, &job.wake, job.cancel).await });
        let failed =
            run_wake_attempts(attempts, Duration::from_secs(30)).await || scan_failed.get();
        if failed {
            // A failed row gets one attempt per pass, even if other jobs signal completion.
            tokio::time::sleep(Duration::from_secs(5)).await;
        } else if changes.changed().await.is_err() {
            return;
        }
    }
}

async fn run_wake_attempts<F: Future<Output = Result<(), Error>>>(
    attempts: impl Stream<Item = F>,
    deadline: Duration,
) -> bool {
    attempts
        .map(|attempt| tokio::time::timeout(deadline, attempt))
        .buffer_unordered(WAKE_CONCURRENCY)
        .fold(false, |failed, result| async move {
            if matches!(result, Ok(Ok(()))) {
                failed
            } else {
                eprintln!("Rust shell wake release pending retry");
                true
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stalled_wake_attempts_release_capacity_for_later_keys() {
        let active = std::cell::Cell::new(0);
        let peak = std::cell::Cell::new(0);
        let finished = std::cell::Cell::new(0);
        struct Active<'a>(&'a std::cell::Cell<usize>);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 1);
            }
        }
        let attempts = stream::iter(0..WAKE_CONCURRENCY + 2).map(|i| {
            let (active, peak, finished) = (&active, &peak, &finished);
            async move {
                active.set(active.get() + 1);
                let _active = Active(active);
                peak.set(peak.get().max(active.get()));
                if i < WAKE_CONCURRENCY {
                    std::future::pending::<()>().await;
                }
                finished.set(finished.get() + 1);
                Ok(())
            }
        });
        assert!(run_wake_attempts(attempts, Duration::from_millis(10)).await);
        assert_eq!(peak.get(), WAKE_CONCURRENCY);
        assert_eq!(finished.get(), 2);
        assert_eq!(active.get(), 0);
    }
}
