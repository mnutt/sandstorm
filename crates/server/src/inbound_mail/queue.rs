//! SMTP success means that every accepted recipient has durable work. If an app
//! receives a message and its acknowledgment is lost, delivery is at least once.
//! Meteor uses the same message and lease records, so pending deliveries survive
//! switching shell modes without re-submitting the SMTP envelope.
use super::delivery;
use crate::{
    backend::Backend,
    repository::{
        inbound_mail::{Job, Mailbox},
        Repository,
    },
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub(super) use crate::repository::inbound_mail::MAX_BYTES;
static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(super) async fn enqueue(
    repo: &Repository,
    recipients: &BTreeMap<String, (String, String)>,
    encoded: &[u8],
) -> capnp::Result<()> {
    repo.enqueue_inbound_mail(recipients, encoded)
        .await
        .map_err(error)?;
    READY.notify_one();
    Ok(())
}

fn error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}

async fn attempt(repo: &Arc<Repository>, backend: &Backend, job: &Job) -> capnp::Result<()> {
    match repo.inbound_mail_target(job).await.map_err(error)? {
        Mailbox::Gone => return Ok(()),
        Mailbox::Paused => return Err(capnp::Error::failed("Grain mailbox paused".into())),
        Mailbox::Available => {}
    }
    let bytes = repo.inbound_mail_bytes(job).await.map_err(error)?;
    delivery::deliver(repo.clone(), backend, job, &bytes).await
}

async fn process(repo: Arc<Repository>, backend: Backend, job: Job) {
    let result =
        match tokio::time::timeout(Duration::from_secs(60), attempt(&repo, &backend, &job)).await {
            Ok(Ok(())) => repo.finish_inbound_mail(&job).await,
            _ => repo.retry_inbound_mail(&job).await,
        };
    if let Err(error) = result {
        eprintln!("Could not update inbound delivery: {error}");
    }
}

pub(super) async fn run(repo: Arc<Repository>, backend: Backend) {
    let mut workers = tokio::task::JoinSet::new();
    let recovery = Duration::from_secs(60);
    loop {
        if workers.len() == 2 {
            workers.join_next().await;
            continue;
        }
        let delay = match repo.next_inbound_mail().await {
            Ok(Some(next)) => {
                let millis = next
                    .timestamp_millis()
                    .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis());
                if millis > 0 {
                    Duration::from_millis(millis as u64).min(recovery)
                } else {
                    match repo.claim_inbound_mail().await {
                        Ok(Some(job)) => {
                            workers.spawn_local(process(repo.clone(), backend.clone(), job));
                            continue;
                        }
                        Ok(None) => continue,
                        Err(error) => {
                            eprintln!("Could not claim inbound delivery: {error}");
                            Duration::from_secs(2)
                        }
                    }
                }
            }
            Ok(None) => recovery,
            Err(error) => {
                eprintln!("Could not read inbound delivery schedule: {error}");
                Duration::from_secs(2)
            }
        };
        // An enqueue on this process wakes immediately. A foreign enqueue or a
        // changed lease is discovered even if the originating process exits.
        tokio::select! {
            _ = READY.notified() => {},
            _ = workers.join_next(), if !workers.is_empty() => {},
            _ = tokio::time::sleep(delay) => {},
        }
    }
}
