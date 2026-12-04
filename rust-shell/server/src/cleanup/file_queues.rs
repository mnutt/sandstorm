//! Each queue has its own I/O slots. A delayed backend acknowledgment for one
//! kind of destructive work cannot prevent other queues from draining.
use super::{
    delete_backup, delete_grain, recover_grain_creation, shutdown_upgraded_grain, Backend, Error,
    FileJobs, Repository,
};
use crate::{
    domain::PendingGrainDeletion,
    repository::{CleanupPage, UpgradeShutdown, WakeLock},
};
use futures::{future::join_all, Future, FutureExt};
use mongodb::bson::DateTime;
use std::{rc::Rc, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    task::{Id, JoinSet},
    time::Instant,
};

const IO_PER_QUEUE: usize = 2;

#[derive(Clone, Copy, Debug)]
enum Queue {
    Upgrade,
    Storage,
    StorageChecks,
    Creation,
    Grain,
    Package,
    Backup,
    Powerbox,
    WakeAcquire,
}

enum Job {
    Upgrade(UpgradeShutdown),
    Storage(String),
    Creation(PendingGrainDeletion),
    Grain(PendingGrainDeletion),
    Package(String),
    Backup(String),
    Powerbox(String),
    WakeAcquire(WakeLock),
}

impl Queue {
    fn collection(self) -> &'static str {
        match self {
            Self::Upgrade => "grains",
            Self::Storage => "users",
            Self::StorageChecks => "rustShellMaintenance",
            Self::Creation | Self::Grain => "rustShellPendingGrainDeletes",
            Self::Package => "packages",
            Self::Backup => "rustShellBackups",
            Self::Powerbox => "rustShellPendingPowerboxResults",
            Self::WakeAcquire => "rustShellPendingWakeAcquires",
        }
    }

    async fn page(
        self,
        repo: &Repository,
        after: Option<&str>,
        cutoff: i64,
    ) -> Result<CleanupPage<Job>, crate::repository::Error> {
        Ok(match self {
            Self::Upgrade => repo.upgrade_shutdown_page(after).await?.map(Job::Upgrade),
            Self::Storage | Self::StorageChecks => repo
                .storage_recount_page(after, matches!(self, Self::StorageChecks))
                .await?
                .map(Job::Storage),
            Self::Creation => repo.grain_creation_page(after).await?.map(Job::Creation),
            Self::Grain => repo.grain_deletion_page(after).await?.map(Job::Grain),
            Self::Package => repo.package_cleanup_page(after).await?.map(Job::Package),
            Self::Backup => repo
                .backup_cleanup_page(after, cutoff)
                .await?
                .map(Job::Backup),
            Self::Powerbox => repo
                .pending_powerbox_page(after, cutoff)
                .await?
                .map(Job::Powerbox),
            Self::WakeAcquire => repo
                .expired_wake_acquire_page(after, cutoff)
                .await?
                .map(Job::WakeAcquire),
        })
    }

    async fn next_deadline(
        self,
        repo: &Repository,
        cutoff: i64,
    ) -> Result<Option<i64>, crate::repository::Error> {
        match self {
            Self::Backup => repo.next_backup_deadline(cutoff).await,
            Self::Powerbox => repo.next_powerbox_deadline(cutoff).await,
            Self::WakeAcquire => repo.next_wake_acquire_deadline(cutoff).await,
            _ => Ok(None),
        }
    }
}

struct Worker {
    repo: Arc<Repository>,
    backend: Backend,
    files: Arc<FileJobs>,
    // Both the account flag and a separate maintenance record can queue an owner.
    recounts: FileJobs,
}

impl Worker {
    async fn execute(&self, job: Job, cutoff: i64) -> Result<(), Error> {
        let repo = &self.repo;
        let backend = &self.backend;
        match job {
            Job::Upgrade(job) => shutdown_upgraded_grain(repo, backend, &job).await?,
            Job::Storage(owner) => {
                let _guard = self.recounts.try_lock(&owner).ok_or(Error::Busy)?;
                crate::storage_usage::recount(repo, backend, &owner).await?;
            }
            Job::Creation(job) => recover_grain_creation(repo, backend, &job).await?,
            Job::Grain(job) => delete_grain(repo, backend, &job).await?,
            Job::Package(id) => {
                if let Some(job) = repo.claim_package_delete(&id).await? {
                    backend.delete_package(&id).await?;
                    repo.finish_package_delete(&job).await?;
                }
            }
            Job::Backup(id) => delete_backup(repo, backend, &self.files, &id).await?,
            Job::Powerbox(id) => repo.reconcile_powerbox_result(&id).await?,
            Job::WakeAcquire(wake) => repo.expire_wake_acquire(&wake, cutoff).await?,
        }
        Ok(())
    }

    async fn run_queue(self: Rc<Self>, queue: Queue) {
        drive(
            self.repo.subscribe_cleanup(queue.collection()),
            async |after, cutoff| queue.page(&self.repo, after.as_deref(), cutoff).await,
            async |cutoff| queue.next_deadline(&self.repo, cutoff).await,
            |job, cutoff| {
                let worker = self.clone();
                async move { worker.execute(job, cutoff).await }
            },
            Job::key,
            matches!(queue, Queue::Storage | Queue::StorageChecks),
        )
        .await;
    }
}

impl Job {
    fn key(&self) -> &str {
        match self {
            Self::Upgrade(job) => &job.grain,
            Self::Creation(job) | Self::Grain(job) => &job.grain_id,
            Self::Storage(id) | Self::Package(id) | Self::Backup(id) | Self::Powerbox(id) => id,
            Self::WakeAcquire(wake) => &wake.token,
        }
    }
}

#[derive(Default)]
struct Active {
    tasks: JoinSet<Result<(), Error>>,
    // At most IO_PER_QUEUE entries. A repeated key is revisited after the old
    // call finishes, in case a newer generation arrived behind the same ID.
    keys: Vec<(Id, String, bool)>,
    rescan: bool,
    failed: bool,
}

impl Active {
    fn contains(&mut self, key: &str) -> bool {
        if let Some((_, _, revisit)) = self.keys.iter_mut().find(|(_, id, _)| id == key) {
            *revisit = true;
            true
        } else {
            false
        }
    }

    async fn complete(&mut self, repeat_on_success: bool) {
        let (id, success) = match self
            .tasks
            .join_next_with_id()
            .await
            .expect("active cleanup task")
        {
            Ok((id, Ok(()))) => (id, true),
            Ok((id, Err(error))) => {
                match error {
                    Error::Storage(e) => eprintln!("Rust shell cleanup storage: {e}"),
                    Error::Backend(e) => eprintln!("Rust shell cleanup backend: {e}"),
                    Error::Busy => (),
                }
                (id, false)
            }
            Err(error) => {
                eprintln!("Rust shell cleanup task interrupted");
                (error.id(), false)
            }
        };
        let pos = self
            .keys
            .iter()
            .position(|(task, _, _)| *task == id)
            .expect("active cleanup key");
        let (_, _, revisit) = self.keys.swap_remove(pos);
        self.failed |= !success;
        self.rescan |= success && (revisit || repeat_on_success);
    }
}

async fn drive<J, F: Future<Output = Result<(), Error>> + 'static>(
    mut changes: watch::Receiver<bool>,
    page: impl AsyncFn(Option<String>, i64) -> Result<CleanupPage<J>, crate::repository::Error>,
    next_deadline: impl AsyncFn(i64) -> Result<Option<i64>, crate::repository::Error>,
    execute: impl Fn(J, i64) -> F,
    key: impl Fn(&J) -> &str,
    repeat_on_success: bool,
) {
    let mut active = Active::default();
    loop {
        changes.borrow_and_update();
        active.rescan = false;
        active.failed = false;
        let cutoff = DateTime::now().timestamp_millis();
        let mut after = None;
        loop {
            let page = match page(after, cutoff).await {
                Ok(page) => page,
                Err(e) => {
                    eprintln!("Rust shell cleanup scan: {e}");
                    active.failed = true;
                    break;
                }
            };
            for job in page.jobs {
                if active.contains(key(&job)) {
                    continue;
                }
                if active.keys.len() == IO_PER_QUEUE {
                    active.complete(repeat_on_success).await;
                }
                let key = key(&job).to_owned();
                let task = active.tasks.spawn_local(execute(job, cutoff));
                active.keys.push((task.id(), key, false));
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        let expiry = match next_deadline(cutoff).await {
            Ok(next) => next.map(|at| {
                let delay = at.saturating_sub(DateTime::now().timestamp_millis()).max(0);
                Instant::now() + Duration::from_millis(delay as u64)
            }),
            Err(error) => {
                eprintln!("Rust shell cleanup deadline: {error}");
                active.failed = true;
                None
            }
        };
        let mut retry = None;
        loop {
            if active.failed {
                retry.get_or_insert_with(|| Instant::now() + Duration::from_secs(5));
            } else if active.rescan {
                break;
            }
            let deadline = match (retry, expiry) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let timer = async {
                if let Some(at) = deadline {
                    tokio::time::sleep_until(at).await;
                } else {
                    std::future::pending().await
                }
            };
            tokio::select! {
                _ = timer => break,
                change = changes.changed(), if retry.is_none() => {
                    if change.is_err() { return; }
                    // Coalesce a burst of durable updates from the same backlog.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    break;
                },
                () = active.complete(repeat_on_success), if !active.tasks.is_empty() => (),
            }
        }
    }
}

pub(super) async fn run(repo: Arc<Repository>, backend: Backend, files: Arc<FileJobs>) {
    let worker = Rc::new(Worker {
        repo,
        backend,
        files,
        recounts: FileJobs::default(),
    });
    join_all(
        [
            Queue::Upgrade,
            Queue::Storage,
            Queue::StorageChecks,
            Queue::Creation,
            Queue::Grain,
            Queue::Package,
            Queue::Backup,
            Queue::Powerbox,
            Queue::WakeAcquire,
        ]
        .map(|queue| worker.clone().run_queue(queue).boxed_local()),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_stalled_cleanup_keeps_a_slot_for_later_work() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (changes, watch) = watch::channel(true);
                let rows = Rc::new(std::cell::RefCell::new(vec!["stalled"]));
                let (started, mut seen) = tokio::sync::mpsc::unbounded_channel();
                let jobs = rows.clone();
                let worker = tokio::task::spawn_local(async move {
                    drive(
                        watch,
                        async |_, _| {
                            Ok(CleanupPage {
                                jobs: jobs.borrow().clone(),
                                next: None,
                            })
                        },
                        async |_| Ok(None),
                        move |id, _| {
                            let started = started.clone();
                            async move {
                                started.send(id).unwrap();
                                if id == "stalled" {
                                    std::future::pending::<()>().await;
                                }
                                Ok(())
                            }
                        },
                        |s| *s,
                        false,
                    )
                    .await;
                });
                assert_eq!(seen.recv().await, Some("stalled"));
                rows.borrow_mut().push("later");
                changes.send_replace(true);
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(3), seen.recv())
                        .await
                        .unwrap(),
                    Some("later")
                );
                worker.abort();
            })
            .await;
    }
}
