//! Execute claimed callbacks on the local RPC event loop. A process loss leaves
//! the lease to expire; a recovered invocation can therefore run more than once.
use crate::{
    backend::Backend,
    repository::{JobOutcome, JobRun, Repository, SavedDriver},
    sandstorm_capnp::{grain_capnp::scheduled_job::callback, supervisor_capnp::supervisor},
};
use std::{collections::HashMap, sync::Arc, time::Duration};

pub(super) const MAX_CONCURRENT_JOBS: usize = 24;
pub(super) const MAX_JOBS_PER_GRAIN: usize = 4;
const HEARTBEAT: Duration = Duration::from_secs(60);

pub(crate) async fn run(repo: Arc<Repository>, backend: Backend) {
    run_queue(&repo, |job| execute(repo.clone(), backend.clone(), job)).await;
}

pub(super) async fn run_queue<F: std::future::Future<Output = ()> + 'static>(
    repo: &Repository,
    execute: impl Fn(JobRun) -> F,
) {
    while let Err(e) = repo.prepare_job_queue().await {
        eprintln!("Rust shell scheduler initialization: {e}");
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
    let mut workers = tokio::task::JoinSet::new();
    // Keep the grain associated with the Tokio task ID so even a panicking
    // callback releases its admission slot when joined.
    let mut active: HashMap<_, String> = HashMap::new();
    loop {
        if workers.len() < MAX_CONCURRENT_JOBS {
            let mut counts = HashMap::new();
            for grain in active.values() {
                *counts.entry(grain).or_insert(0usize) += 1;
            }
            let saturated: Vec<&str> = counts
                .into_iter()
                .filter(|(_, count)| *count >= MAX_JOBS_PER_GRAIN)
                .map(|(grain, _)| grain.as_str())
                .collect();
            match repo.claim_due_job(&saturated).await {
                Ok(Some(job)) => {
                    let grain = job.grain().unwrap_or_default().to_owned();
                    let task = workers.spawn_local(execute(job));
                    active.insert(task.id(), grain);
                    continue;
                }
                Ok(None) => {}
                Err(e) => eprintln!("Rust shell scheduler claim: {e}"),
            }
        }
        tokio::select! {
            Some(result) = workers.join_next_with_id(), if !workers.is_empty() => {
                let id = match result {
                    Ok((id, ())) => id,
                    Err(error) => {
                        eprintln!("Rust shell scheduler task: {error}");
                        error.id()
                    }
                };
                active.remove(&id);
            }
            _ = tokio::time::sleep(Duration::from_secs(15)), if active.len() < MAX_CONCURRENT_JOBS => {}
        }
    }
}

async fn execute(repo: Arc<Repository>, backend: Backend, job: JobRun) {
    let outcome = if job.exhausted() {
        JobOutcome::Disconnected
    } else {
        tokio::select! {
            biased;
            () = maintain_lease(&repo, &job) => return,
            result = invoke(&repo, &backend, &job) => result,
        }
    };
    if let Err(e) = repo.finish_job(&job, outcome).await {
        eprintln!("Rust shell scheduler completion: {e}");
    }
}

async fn maintain_lease(repo: &Repository, job: &JobRun) {
    let mut deadline = job.deadline;
    loop {
        let renewal = async {
            tokio::time::sleep(HEARTBEAT).await;
            let next = JobRun::next_deadline();
            repo.renew_job(job).await.map(|owned| owned.then_some(next))
        };
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return,
            result = renewal => match result {
                Ok(Some(next)) => deadline = next,
                Ok(None) => return,
                Err(error) => { eprintln!("Rust shell scheduler lease: {error}"); return; }
            }
        }
    }
}

async fn invoke(repo: &Arc<Repository>, backend: &Backend, job: &JobRun) -> JobOutcome {
    let (Ok(grain), Ok(token)) = (job.grain(), job.callback()) else {
        return JobOutcome::Failed("failed");
    };
    let driver = match repo.scheduled_callback(grain, token).await {
        Ok(driver) => driver,
        Err(crate::repository::Error::Storage(_)) => return JobOutcome::Disconnected,
        Err(_) => return JobOutcome::Failed("failed"),
    };
    let SavedDriver::Object {
        bytes,
        provider,
        parent,
    } = &driver
    else {
        return JobOutcome::Failed("failed");
    };
    let rpc = async {
        let (cap, supervisor) = crate::app_services::restore_saved_object(
            repo.clone(),
            backend,
            provider,
            bytes,
            parent,
            Some(grain),
        )
        .await?;
        cap.client.when_resolved().await?;
        repo.admit_scheduled_callback(grain, token, &driver)
            .await
            .map_err(|e| match e {
                crate::repository::Error::Storage(_) => capnp::Error::disconnected(e.to_string()),
                _ => capnp::Error::failed(e.to_string()),
            })?;
        let callback: callback::Client = capnp::capability::FromClientHook::new(cap.client.hook);
        dispatch(repo, job, callback, supervisor, HEARTBEAT).await
    };
    match rpc.await {
        Ok(cancel) => JobOutcome::Ran { cancel },
        Err(e) => match e.kind {
            capnp::ErrorKind::Disconnected => JobOutcome::Disconnected,
            capnp::ErrorKind::Overloaded => JobOutcome::Failed("overloaded"),
            capnp::ErrorKind::Unimplemented => JobOutcome::Failed("unimplemented"),
            _ => JobOutcome::Failed("failed"),
        },
    }
}

pub(super) async fn dispatch(
    repo: &Repository,
    job: &JobRun,
    callback: callback::Client,
    supervisor: supervisor::Client,
    keepalive_interval: Duration,
) -> capnp::Result<bool> {
    // Restore may have taken longer than a lease. Fence the external call after
    // callback authorization and before sending anything to the application.
    let deadline = JobRun::next_deadline();
    if !repo
        .renew_job(job)
        .await
        .map_err(|e| capnp::Error::disconnected(e.to_string()))?
        || tokio::time::Instant::now() >= deadline
    {
        return Err(capnp::Error::disconnected(
            "Scheduled job lease expired.".into(),
        ));
    }
    let call = callback.run_request().send().promise;
    let keep_alive = async {
        loop {
            tokio::time::sleep(keepalive_interval).await;
            supervisor.keep_alive_request().send().promise.await?;
        }
    };
    tokio::select! {
        biased;
        result = call => Ok(result?.get()?.get_cancel_future_runs()),
        result = keep_alive => result,
    }
}
