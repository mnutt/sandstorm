//! Execute claimed callbacks on the local RPC event loop. A process loss leaves
//! the lease to expire; a recovered invocation can therefore run more than once.
use crate::{
    backend::Backend,
    repository::{JobOutcome, JobRun, Repository, SavedDriver},
    sandstorm_capnp::grain_capnp::scheduled_job::callback,
};
use std::{sync::Arc, time::Duration};

pub(crate) async fn run(repo: Arc<Repository>, backend: Backend) {
    while let Err(e) = repo.prepare_job_queue().await {
        eprintln!("Rust shell scheduler initialization: {e}");
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
    loop {
        match repo.claim_due_job().await {
            Ok(Some(job)) => {
                tokio::task::spawn_local(execute(repo.clone(), backend.clone(), job));
                continue;
            }
            Ok(None) => {}
            Err(e) => eprintln!("Rust shell scheduler claim: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn execute(repo: Arc<Repository>, backend: Backend, job: JobRun) {
    let outcome = if job.exhausted() {
        JobOutcome::Disconnected
    } else {
        let invocation = invoke(&repo, &backend, &job);
        tokio::pin!(invocation);
        loop {
            tokio::select! {
                result = &mut invocation => break result,
                _ = tokio::time::sleep(Duration::from_secs(60)) => match repo.renew_job(&job).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => { eprintln!("Rust shell scheduler lease: {e}"); return; }
                }
            }
        }
    };
    if let Err(e) = repo.finish_job(&job, outcome).await {
        eprintln!("Rust shell scheduler completion: {e}");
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
        let mut call = callback.run_request().send().promise;
        loop {
            tokio::select! {
                result = &mut call => return capnp::Result::Ok(result?.get()?.get_cancel_future_runs()),
                _ = tokio::time::sleep(Duration::from_secs(60)) => {
                    supervisor.keep_alive_request().send().promise.await?;
                }
            }
        }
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
