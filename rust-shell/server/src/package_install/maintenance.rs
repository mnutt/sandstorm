//! Independent durable maintenance jobs; failed optional lookups cannot block installs.
use super::network;
use crate::{
    application_error::Error,
    repository::{AppIndexEntry, MaintenanceJob, Repository},
};
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::time::Instant;

#[derive(Deserialize)]
struct Index {
    apps: Vec<AppIndexEntry>,
}
pub(crate) async fn refresh(repo: &Repository, job: &MaintenanceJob) -> Result<(), String> {
    let (timeout, limit) = if job.id == "appIndex" {
        (Duration::from_secs(30), 16 * 1024 * 1024)
    } else {
        (Duration::from_secs(5), 1024 * 1024)
    };
    let request = async {
        let url = if job.id == "appIndex" {
            format!("{}/apps/index.json", job.url.trim_end_matches('/'))
        } else {
            job.url.clone()
        };
        let response = network::download(repo, &url).await?;
        crate::outbound_http::bounded_body(response, limit, "Metadata response too large.")
            .await
            .map_err(str::to_owned)
    };
    let bytes = tokio::time::timeout(timeout, request)
        .await
        .map_err(|_| "Metadata request timed out.".to_owned())??;
    if job.id == "appIndex" {
        let index: Index = parse_metadata(bytes).await?;
        repo.apply_app_index(&job.url, &index.apps)
            .await
            .map_err(|error| {
                let _: Error = error.into();
                "Could not publish the app index.".to_owned()
            })?;
        repo.finish_index_refresh(job).await.map_err(|error| {
            let _: Error = error.into();
            "Could not record the app index refresh.".to_owned()
        })
    } else {
        let value = parse_metadata(bytes).await?;
        repo.publish_keybase(job, &value).await.map_err(|error| {
            let _: Error = error.into();
            "Could not publish the author profile.".to_owned()
        })
    }
}
async fn parse_metadata<T: serde::de::DeserializeOwned + Send + 'static>(
    bytes: Vec<u8>,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || serde_json::from_slice(&bytes))
        .await
        .map_err(|_| "Metadata parser interrupted.".to_owned())?
        .map_err(|_| "Invalid metadata response.".to_owned())
}

pub async fn run(repo: Arc<Repository>) {
    let mut changes = repo.subscribe_file_changes();
    let mut tasks = tokio::task::JoinSet::new();
    let mut task_keys: HashMap<_, String> = HashMap::new();
    let mut after_package = String::new();
    loop {
        changes.borrow_and_update();
        let mut deadline;
        let lookups: Vec<_> = task_keys
            .values()
            .filter(|key| key.starts_with("keybase:"))
            .cloned()
            .collect();
        match repo.maintenance_plan(&lookups).await {
            Ok((jobs, next)) => {
                deadline = next.map(|at| {
                    Instant::now()
                        + Duration::from_millis(
                            at.saturating_sub(mongodb::bson::DateTime::now().timestamp_millis())
                                .max(0) as u64,
                        )
                });
                for job in jobs {
                    let key = job.id.clone();
                    if task_keys.values().any(|running| running == &key) {
                        continue;
                    }
                    let repo = repo.clone();
                    let handle = tasks.spawn_local(async move {
                        if let Err(message) = refresh(&repo, &job).await {
                            eprintln!("Rust shell maintenance: {message}");
                            if let Err(error) = repo.maintenance_failed(&job, &message).await {
                                let _: Error = error.into();
                            }
                        }
                    });
                    task_keys.insert(handle.id(), key);
                }
            }
            Err(error) => {
                let _: Error = error.into();
                deadline = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        let slots = 4 - task_keys
            .values()
            .filter(|k| k.starts_with("notify:"))
            .count();
        let mut page = repo.pending_app_notifications(&after_package, slots).await;
        if slots > 0 && !after_package.is_empty() && page.as_ref().is_ok_and(Vec::is_empty) {
            after_package.clear();
            page = repo.pending_app_notifications(&after_package, slots).await;
        }
        match page {
            Ok(ids) => {
                for id in ids {
                    after_package.clone_from(&id);
                    let key = format!("notify:{id}");
                    if task_keys.values().any(|running| running == &key) {
                        continue;
                    }
                    let repo = repo.clone();
                    let handle = tasks.spawn_local(async move {
                        if let Err(error) = repo.notify_app_update(&id).await {
                            let _: Error = error.into();
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    });
                    task_keys.insert(handle.id(), key);
                }
            }
            Err(error) => {
                let _: Error = error.into();
                deadline = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        let timer = async {
            if let Some(at) = deadline {
                tokio::time::sleep_until(at).await
            } else {
                std::future::pending::<()>().await
            }
        };
        tokio::select! {
            _=timer=>{},
            result=changes.changed()=>{if result.is_err(){return}},
            Some(result)=tasks.join_next_with_id(), if !tasks.is_empty()=>{
                let id=match result {Ok((id,()))=>id,Err(error)=>error.id()};
                task_keys.remove(&id);
            }
        }
    }
}
