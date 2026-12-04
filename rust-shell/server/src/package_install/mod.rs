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
pub const MAX_PACKAGE_BYTES: usize = 1024 * 1024 * 1024;
const PACKAGE_TOO_LARGE: &str = "Package exceeds the 1 GiB size limit.";
pub const UPLOAD_QUEUE: usize = 4;
const UPLOAD_WORKERS: usize = 4;
const INSTALL_WORKERS: usize = 4;

pub async fn upload(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str()) {
        return auth::upload_error((StatusCode::FORBIDDEN, "Invalid upload origin.".into()));
    }
    let Some(session) = auth::session(&state.auth, &headers) else {
        return auth::upload_error((
            StatusCode::UNAUTHORIZED,
            "Sign in to upload a package.".into(),
        ));
    };
    let Some(repo) = &session.repository else {
        return auth::upload_error(crate::backend::unavailable().into());
    };
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|size| size > MAX_PACKAGE_BYTES as u64)
    {
        return auth::upload_error((StatusCode::PAYLOAD_TOO_LARGE, PACKAGE_TOO_LARGE.into()));
    }
    let Ok(slot) = state.package_uploads.try_reserve() else {
        return auth::upload_error((
            StatusCode::SERVICE_UNAVAILABLE,
            "Package uploads are busy. Try again shortly.".into(),
        ));
    };
    if let Err(error) = repo.check_package_upload(&session.token).await {
        return auth::upload_error(error.into());
    }
    let (reply, result) = oneshot::channel();
    slot.send(Upload {
        session,
        body,
        reply,
    });
    match result.await {
        Ok(Ok(id)) => id.into_response(),
        Ok(Err(error)) => auth::upload_error(error),
        Err(_) => auth::upload_error(crate::backend::unavailable().into()),
    }
}

fn verification_error(error: crate::backend::Error) -> Error {
    let invalid = matches!(&error, crate::backend::Error::Uncertain {source:Some(source),..} if source.kind == capnp::ErrorKind::Failed);
    if invalid {
        (
            StatusCode::BAD_REQUEST,
            "Could not verify this SPK. Choose a valid Sandstorm package and try again.".into(),
        )
    } else {
        error.into()
    }
}

async fn publish_upload(
    repo: &Repository,
    job: &PackageJob,
    info: &crate::domain::VerifiedPackage,
) -> Result<(), Error> {
    match repo.publish_package(job, info).await {
        Ok(()) => Ok(()),
        Err(
            error @ (crate::repository::Error::Unauthorized
            | crate::repository::Error::PackageUploadForbidden
            | crate::repository::Error::Invalid(_)),
        ) => {
            repo.fail_uploaded_package(job, Some(&info.app_id), &error.to_string())
                .await?;
            Err(error.into())
        }
        Err(error) => Err(error.into()),
    }
}

async fn receive_upload(session: Session, body: Body) -> Result<String, Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(crate::backend::unavailable)?;
    let backend = session
        .backend
        .as_ref()
        .ok_or_else(crate::backend::unavailable)?;
    let mut too_large = false;
    let stream =
        network::package_chunks(body.into_data_stream(), MAX_PACKAGE_BYTES, &mut too_large);
    let staged = backend
        .stage_package(Box::pin(stream), None)
        .await
        .map_err(|error| {
            if too_large {
                (StatusCode::PAYLOAD_TOO_LARGE, PACKAGE_TOO_LARGE.into())
            } else {
                verification_error(error)
            }
        })?;
    let id = staged.id.clone();
    // Leave recovery a full minute beyond the RPC's deadline.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    if let Some(job) = repo.reserve_package_upload(&session.token, &id).await? {
        if tokio::time::Instant::now() >= deadline {
            return Err(crate::backend::unavailable().into());
        }
        let info = tokio::time::timeout_at(deadline, staged.save())
            .await
            .map_err(|_| crate::backend::uncertain())?
            .map_err(verification_error)?;
        publish_upload(repo, &job, &info).await?;
    }
    Ok(id)
}

pub async fn uploads(mut requests: mpsc::Receiver<Upload>) {
    let mut jobs = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(request)=requests.recv(), if jobs.len()<UPLOAD_WORKERS => {
                jobs.spawn_local(async move {
                    let result=receive_upload(request.session,request.body).await;
                    let _=request.reply.send(result);
                });
            }
            Some(_)=jobs.join_next(), if !jobs.is_empty()=>{},
            else=>break,
        }
    }
}
pub async fn run(repo: Arc<Repository>, backend: Backend) {
    let mut previous = Vec::new();
    let mut cursor = String::new();
    let mut active: HashMap<(String, String), tokio::task::AbortHandle> = HashMap::new();
    let mut jobs = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            result=repo.wait_for_package_jobs(&previous, INSTALL_WORKERS, &cursor)=>match result {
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
                                process_job(&repo,&backend,&job).await;
                                task_key
                            });
                            entry.insert(handle);
                            cursor.clone_from(&key.0);
                        }
                    }
                    previous=pending;
                }
                Err(error)=>{let _:Error=error.into();tokio::time::sleep(Duration::from_secs(5)).await;}
            },
            Some(result)=jobs.join_next(), if !jobs.is_empty()=>{
                if let Ok(key)=result {
                    active.remove(&key);
                    previous.retain(|job| !(job.id==key.0 && job.generation==key.1));
                } else {
                    previous.retain(|job| active.get(&(job.id.clone(),job.generation.clone())).is_some_and(|handle| !handle.is_finished()));
                }
            }
        }
    }
}
async fn process_job(repo: &Repository, backend: &Backend, job: &PackageJob) {
    if job.upload_session.is_some() {
        // An expired reservation may have lost its save acknowledgement.
        // Only a successful backend lookup establishes presence or absence.
        let recovered = match backend.package(&job.id).await {
            Ok(Some(info)) => publish_upload(repo, job, &info).await,
            Ok(None) => repo
                .fail_uploaded_package(job, None, "Package upload was interrupted.")
                .await
                .map_err(Into::into),
            Err(error) => Err(error.into()),
        };
        if recovered.is_err() {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    } else if let Err(error) = install(repo, backend, job).await {
        if let Err(failure) = repo
            .package_progress(job, "failed", 0.0, Some(&error))
            .await
        {
            let _: Error = failure.into();
            tokio::time::sleep(Duration::from_secs(5)).await;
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
            if length.is_some_and(|size| size > MAX_PACKAGE_BYTES as u64) {
                return Err(PACKAGE_TOO_LARGE.into());
            }
            let mut received = 0u64;
            let mut last = std::time::Instant::now();
            let mut too_large = false;
            let stream =
                network::package_chunks(response.bytes_stream(), MAX_PACKAGE_BYTES, &mut too_large)
                    .then(|chunk| {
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
            let staged = backend.stage_package(Box::pin(stream),Some(&job.id)).await.map_err(|error| {
                if too_large { return PACKAGE_TOO_LARGE.to_owned(); }
                let _: Error = error.into();
                "Package verification failed. The SPK may be invalid or may not match the requested package ID.".to_owned()
            })?;
            if !repo
                .package_progress(job, "verify", 1.0, None)
                .await
                .map_err(|_| "Could not save verification progress.")?
            {
                return Err("Installation request is no longer active.".into());
            }
            staged.save().await.map_err(|error| {
                let _: Error = error.into();
                "Package verification failed. The SPK may be invalid.".to_owned()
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
