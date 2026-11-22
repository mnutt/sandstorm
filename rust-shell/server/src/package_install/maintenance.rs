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
    let timeout = if job.id == "appIndex" {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
    };
    let request = async {
        let url = if job.id == "appIndex" {
            format!("{}/apps/index.json", job.url.trim_end_matches('/'))
        } else {
            job.url.clone()
        };
        let response = network::download(repo, &url).await?;
        response
            .json::<serde_json::Value>()
            .await
            .map_err(|_| "Invalid metadata response.".to_owned())
    };
    let value = tokio::time::timeout(timeout, request)
        .await
        .map_err(|_| "Metadata request timed out.".to_owned())??;
    if job.id == "appIndex" {
        let index: Index =
            serde_json::from_value(value).map_err(|_| "Invalid app index.".to_owned())?;
        for app in &index.apps {
            app.validate()
                .map_err(|_| "Invalid app index entry.".to_owned())?;
        }
        for app in index.apps {
            repo.apply_app_index_entry(&job.url, &app)
                .await
                .map_err(|error| {
                    let _: Error = error.into();
                    "Could not publish the app index.".to_owned()
                })?;
        }
        repo.finish_index_refresh(job).await.map_err(|error| {
            let _: Error = error.into();
            "Could not record the app index refresh.".to_owned()
        })
    } else {
        repo.publish_keybase(job, &value).await.map_err(|error| {
            let _: Error = error.into();
            "Could not publish the author profile.".to_owned()
        })
    }
}
pub async fn run(repo: Arc<Repository>) {
    let mut changes = repo.subscribe_file_changes();
    let mut tasks = tokio::task::JoinSet::new();
    let mut active = HashMap::new();
    let mut task_keys = HashMap::new();
    loop {
        changes.borrow_and_update();
        let mut deadline;
        match repo.maintenance_plan().await {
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
                    if active.contains_key(&key) {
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
                    task_keys.insert(handle.id(), key.clone());
                    active.insert(key, handle);
                }
            }
            Err(error) => {
                let _: Error = error.into();
                deadline = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        match repo.pending_app_notifications().await {
            Ok(ids) => {
                for id in ids {
                    let key = format!("notify:{id}");
                    if active.contains_key(&key) {
                        continue;
                    }
                    let repo = repo.clone();
                    let handle = tasks.spawn_local(async move {
                        if let Err(error) = repo.notify_app_update(&id).await {
                            let _: Error = error.into();
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    });
                    task_keys.insert(handle.id(), key.clone());
                    active.insert(key, handle);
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
                if let Some(key)=task_keys.remove(&id) {active.remove(&key);}
            }
        }
    }
}
