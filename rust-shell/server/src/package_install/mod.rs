//! Native installer orchestration. Durable downloads outlive browser capabilities.
pub mod maintenance;
mod network;
use crate::{
    application_error::Error,
    auth,
    backend::Backend,
    repository::{PackageJob, Repository},
    session::Session,
    AppState,
};
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

pub struct Upload {
    pub session: Session,
    pub body: Body,
    pub reply: oneshot::Sender<Result<String, Error>>,
}
async fn reject(body: Body, response: Response) -> Response {
    // Finish the request body before reusing the gateway's HTTP/1 connection.
    // Discard chunks as they arrive; never buffer an unauthorized upload.
    let mut stream = body.into_data_stream();
    while let Some(Ok(_)) = stream.next().await {}
    response
}
pub async fn upload(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str()) {
        return reject(body, StatusCode::FORBIDDEN.into_response()).await;
    }
    let Some(session) = auth::session(&state.auth, &headers) else {
        return reject(body, StatusCode::UNAUTHORIZED.into_response()).await;
    };
    let Some(repo) = &session.repository else {
        return reject(body, StatusCode::SERVICE_UNAVAILABLE.into_response()).await;
    };
    if let Err(error) = repo.check_package_upload(&session.token).await {
        return reject(body, auth::error(error.into())).await;
    }
    let (reply, result) = oneshot::channel();
    if state
        .package_uploads
        .send(Upload {
            session,
            body,
            reply,
        })
        .is_err()
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match result.await {
        Ok(Ok(id)) => id.into_response(),
        Ok(Err(error)) => auth::error(error),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}
pub async fn uploads(mut requests: mpsc::UnboundedReceiver<Upload>) {
    let mut jobs = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(request)=requests.recv()=> {jobs.spawn_local(async move {
                let result=async {
                    let repo=request.session.repository.as_ref().ok_or_else(crate::backend::unavailable)?;
                    let backend=request.session.backend.as_ref().ok_or_else(crate::backend::unavailable)?;
                    let mut stream=request.body.into_data_stream().map(|chunk|chunk.map_err(|_|"Package upload interrupted.".into()));
                    let received=backend.receive_package(&mut stream,None).await;
                    while let Some(Ok(_)) = stream.next().await {}
                    let info=received.map_err(|error| {
                        let invalid = matches!(&error, crate::backend::Error::Uncertain {source:Some(source),..} if source.kind == capnp::ErrorKind::Failed);
                        let _:Error=error.into();
                        if invalid {
                            (StatusCode::BAD_REQUEST,"Could not verify this SPK. Choose a valid Sandstorm package and try again.".into())
                        } else {
                            (StatusCode::BAD_GATEWAY,"Could not confirm the package upload. Check the installation before trying again.".into())
                        }
                    })?;
                    repo.check_package_upload(&request.session.token).await?;
                    repo.request_package(&request.session.token,&info.id,"",true).await?;
                    Ok(info.id)
                }.await;
                let _=request.reply.send(result);
            });}
            Some(_)=jobs.join_next(), if !jobs.is_empty()=>{},
            else=>break,
        }
    }
}
pub async fn run(repo: Arc<Repository>, backend: Backend) {
    let mut previous = Vec::new();
    let mut active: HashMap<(String, String), tokio::task::AbortHandle> = HashMap::new();
    let mut jobs = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            result=repo.wait_for_package_jobs(&previous)=>match result {
                Ok(pending)=> {
                    active.retain(|key, handle| {
                        let retained = pending.iter().any(|job| job.id == key.0 && job.generation == key.1) && !handle.is_finished();
                        if !retained { handle.abort(); }
                        retained
                    });
                    for job in &pending {
                        let key=(job.id.clone(),job.generation.clone());
                        if let std::collections::hash_map::Entry::Vacant(entry) = active.entry(key.clone()) {
                            let (repo,backend,job)=(repo.clone(),backend.clone(),job.clone());
                            let task_key = key.clone();
                            let handle = jobs.spawn_local(async move {
                                if let Err(error)=install(&repo,&backend,&job).await {
                                    if let Err(failure)=repo.package_progress(&job,"failed",0.0,Some(&error)).await {
                                        let _:Error=failure.into();
                                        tokio::time::sleep(Duration::from_secs(5)).await;
                                    }
                                }
                                task_key
                            });
                            entry.insert(handle);
                        }
                    }
                    previous=pending;
                }
                Err(error)=>{let _:Error=error.into();tokio::time::sleep(Duration::from_secs(5)).await;}
            },
            Some(result)=jobs.join_next(), if !jobs.is_empty()=>{
                if let Ok(key)=result {active.remove(&key);}
                previous.clear();
            }
        }
    }
}
async fn install(repo: &Repository, backend: &Backend, job: &PackageJob) -> Result<(), String> {
    let info = match backend
        .package(&job.id)
        .await
        .map_err(|_| "Could not read the package from the backend.")?
    {
        Some(info) => info,
        None => {
            if job.url.is_empty() {
                return Err("Unknown package ID, and no URL was provided.".into());
            }
            let response = network::download(repo, &job.url).await?;
            let length = response.content_length();
            let mut received = 0u64;
            let mut last = std::time::Instant::now();
            let stream = response.bytes_stream().then(|chunk| {
                let chunk = chunk.map_err(|_| "Package download was interrupted.".to_owned());
                if let Ok(bytes) = &chunk {
                    received += bytes.len() as u64;
                }
                let progress = length
                    .filter(|v| *v > 0)
                    .map(|v| received as f64 / v as f64)
                    .unwrap_or(received as f64);
                let update = last.elapsed() >= Duration::from_millis(500);
                if update {
                    last = std::time::Instant::now();
                }
                async move {
                    if update {
                        repo.package_progress(job, "download", progress, None)
                            .await
                            .map_err(|_| "Could not save download progress.")?;
                    }
                    chunk
                }
            });
            let stream = stream.chain(futures::stream::once(async {
                repo.package_progress(job, "verify", 1.0, None)
                    .await
                    .map_err(|_| "Could not save verification progress.".to_owned())?;
                Ok(axum::body::Bytes::new())
            }));
            backend.receive_package(Box::pin(stream),Some(&job.id)).await.map_err(|error| {
                let _:Error=error.into();
                "Package verification failed. The SPK may be invalid or may not match the requested package ID.".to_owned()
            })?
        }
    };
    repo.package_progress(job, "analyze", 1.0, None)
        .await
        .map_err(|_| "Could not save installation progress.")?;
    repo.publish_package(job, &info).await.map_err(|error| {
        let _: Error = error.into();
        "Could not publish the verified package. Retry the installation.".into()
    })
}
