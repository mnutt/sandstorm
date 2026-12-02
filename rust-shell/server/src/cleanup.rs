//! Durable cleanup orchestration. Storage and backend adapters know nothing
//! about each other; independent jobs cannot hold up unrelated file cleanup.
use crate::{
    backend::Backend, domain::PendingGrainDeletion, file_jobs::FileJobs, repository::Repository,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    task::{Id, JoinSet},
    time::Instant,
};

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
    // Replaying this RPC is safe: the supervisor matches both ID and token, and drops once.
    backend
        .connect()
        .await?
        .finish_wake_lock(&wake.grain, wake.id, &wake.token, false)
        .await?;
    repo.finish_wake_release(wake).await?;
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
    let target = connection.pin_grain_shutdown(&job.grain, job.generation).await?;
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
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Job {
    Upgrade(String, u32),
    Storage(String),
    GrainCreation(String),
    Grain(String),
    Backup(String),
    Powerbox(String),
    Wake(String),
    Package(String),
}
#[derive(Default)]
struct Jobs {
    tasks: JoinSet<Result<(), Error>>,
    ids: HashMap<Id, Job>,
    keys: HashSet<Job>,
    rescan_storage: bool,
}
impl Jobs {
    fn start(
        &mut self,
        key: Job,
        job: impl std::future::Future<Output = Result<(), Error>> + 'static,
    ) {
        if !self.keys.insert(key.clone()) {
            return;
        }
        let id = self.tasks.spawn_local(job).id();
        self.ids.insert(id, key);
    }
    async fn complete(&mut self) -> bool {
        let Some(result) = self.tasks.join_next_with_id().await else {
            return false;
        };
        let (id, failed) = match result {
            Ok((id, Ok(()))) => (id, false),
            Ok((id, Err(error))) => {
                // Never print a driver's raw error: it may contain documents.
                match error {
                    Error::Storage(e) => eprintln!("Rust shell cleanup storage: {e}"),
                    Error::Backend(e) => eprintln!("Rust shell cleanup backend: {e}"),
                    Error::Busy => {}
                }
                (id, true)
            }
            Err(error) => {
                eprintln!("Rust shell cleanup task interrupted");
                (error.id(), true)
            }
        };
        if let Some(key) = self.ids.remove(&id) {
            self.keys.remove(&key);
            self.rescan_storage = matches!(key, Job::Storage(_)) && !failed;
        }
        failed
    }
}
pub async fn run(repo: Arc<Repository>, backend: Backend, files: Arc<FileJobs>) {
    let mut changes = repo.subscribe_file_changes();
    let mut jobs = Jobs::default();
    let mut retry = None;
    loop {
        changes.borrow_and_update();
        match repo.pending_upgrades(None).await {
            Ok(pending) => {
                for job in pending {
                    let (repo, backend) = (repo.clone(), backend.clone());
                    jobs.start(
                        Job::Upgrade(job.grain.clone(), job.generation),
                        async move { shutdown_upgraded_grain(&repo, &backend, &job).await },
                    );
                }
            }
            Err(error) => {
                eprintln!("Rust shell upgrade shutdown scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.pending_storage_recounts().await {
            Ok(owners) => {
                for owner in owners {
                    let (repo, backend) = (repo.clone(), backend.clone());
                    jobs.start(Job::Storage(owner.clone()), async move {
                        crate::storage_usage::recount(&repo, &backend, &owner).await
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell storage recount scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.unfinished_grain_creations().await {
            Ok(pending) => {
                for job in pending {
                    let repo = repo.clone();
                    let files = files.clone();
                    jobs.start(Job::GrainCreation(job.grain_id.clone()), async move {
                        let _guard = files.try_lock(&job.grain_id).ok_or(Error::Busy)?;
                        repo.abandon_grain_creation(&job.grain_id, &job.owner_id)
                            .await?;
                        Ok(())
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell cleanup creation scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.pending_grain_deletes().await {
            Ok(pending) => {
                for job in pending {
                    let repo = repo.clone();
                    let backend = backend.clone();
                    jobs.start(Job::Grain(job.grain_id.clone()), async move {
                        delete_grain(&repo, &backend, &job).await
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell cleanup scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.pending_wake_releases().await {
            Ok(pending) => {
                for wake in pending {
                    let (repo, backend) = (repo.clone(), backend.clone());
                    jobs.start(
                        Job::Wake(crate::repository::token_hash(&wake.token)),
                        async move { release_wake(&repo, &backend, &wake).await },
                    );
                }
            }
            Err(error) => {
                eprintln!("Rust shell wake release scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.package_cleanup_candidates().await {
            Ok(ids) => {
                for id in ids {
                    let (repo, backend) = (repo.clone(), backend.clone());
                    jobs.start(Job::Package(id.clone()), async move {
                        if let Some(job) = repo.claim_package_delete(&id).await? {
                            backend.delete_package(&id).await?;
                            repo.finish_package_delete(&job).await?;
                        }
                        Ok(())
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell package cleanup scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        let mut expiry = None;
        match repo.backup_cleanup().await {
            Ok((pending, next)) => {
                expiry = next.map(|deadline| {
                    Instant::now()
                        + Duration::from_millis(
                            deadline
                                .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis())
                                .max(0) as u64,
                        )
                });
                for id in pending {
                    let repo = repo.clone();
                    let backend = backend.clone();
                    let files = files.clone();
                    jobs.start(Job::Backup(id.clone()), async move {
                        delete_backup(&repo, &backend, &files, &id).await
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell cleanup scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.pending_powerbox_results().await {
            Ok((ids, next)) => {
                if let Some(at) = next {
                    let delay = at
                        .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis())
                        .max(0);
                    let at = Instant::now() + Duration::from_millis(delay as u64);
                    expiry = Some(expiry.map_or(at, |backup| backup.min(at)));
                }
                for id in ids {
                    let repo = repo.clone();
                    jobs.start(Job::Powerbox(id.clone()), async move {
                        repo.reconcile_powerbox_result(&id).await?;
                        Ok(())
                    });
                }
            }
            Err(error) => {
                eprintln!("Rust shell Powerbox cleanup scan: {error}");
                retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        // Completion alone does not immediately resubmit a failed job. Other
        // jobs continue, while failed/busy jobs wait for the normal retry tick.
        loop {
            let deadline = match (retry, expiry) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let timer = async {
                if let Some(at) = deadline {
                    tokio::time::sleep_until(at).await
                } else {
                    std::future::pending::<()>().await
                }
            };
            tokio::select! {
                _=timer=>{retry=None;break;},
                result=changes.changed()=>{if result.is_err(){return;}break;},
                failed=jobs.complete(), if !jobs.tasks.is_empty()=>{
                    if failed {retry.get_or_insert_with(||Instant::now()+Duration::from_secs(5));}
                    if std::mem::take(&mut jobs.rescan_storage) { break; }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(flavor = "current_thread")]
    async fn independent_jobs_progress_and_same_job_is_not_duplicated() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut jobs = Jobs::default();
                let blocked = Job::Grain("blocked".into());
                let (release, wait) = tokio::sync::oneshot::channel();
                jobs.start(blocked.clone(), async move {
                    wait.await.unwrap();
                    Ok(())
                });
                jobs.start(blocked.clone(), async { panic!("duplicate job ran") });
                jobs.start(Job::Backup("independent".into()), async { Ok(()) });
                assert!(
                    !tokio::time::timeout(Duration::from_secs(1), jobs.complete())
                        .await
                        .unwrap()
                );
                assert_eq!(jobs.keys.len(), 1);
                assert!(jobs.keys.contains(&blocked));
                jobs.start(Job::Backup("failed".into()), async { Err(Error::Busy) });
                assert!(jobs.complete().await);
                assert_eq!(jobs.keys.len(), 1);
                release.send(()).unwrap();
                assert!(!jobs.complete().await);
                assert!(jobs.keys.is_empty());
                assert!(jobs.ids.is_empty());
            })
            .await;
    }
}
