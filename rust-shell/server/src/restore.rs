//! Backup bytes use same-origin HTTP; a scoped RPC capability owns restoration.
use crate::{
    application_error::Error, auth, backend, session::Session, shell_capnp as api, AppState,
};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use std::rc::Rc;
use tokio::io::AsyncWriteExt;

pub struct Restore {
    pub session: Session,
    pub id: String,
}
pub(crate) async fn refresh_ldap_quota(session: &Session) -> Result<(), Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(backend::unavailable)?;
    if repo.restore_needs_ldap_refresh(&session.token).await? {
        repo.refresh_directory_quota(&session.token).await?;
    }
    Ok(())
}
pub async fn prepare(session: &Session) -> Result<String, Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(backend::unavailable)?;
    session.backend.as_ref().ok_or_else(backend::unavailable)?;
    refresh_ldap_quota(session).await?;
    Ok(repo.prepare_restore(&session.token).await?)
}
impl api::backup_restore::Server for Restore {
    async fn restore(
        self: Rc<Self>,
        _: api::backup_restore::RestoreParams,
        mut results: api::backup_restore::RestoreResults,
    ) -> capnp::Result<()> {
        // Keep the claimed mutation alive if the browser drops its connection.
        let session = self.session.clone();
        let id = self.id.clone();
        let result = tokio::task::spawn_local(restore(session, RestoreSource::Upload(id)))
            .await
            .unwrap_or_else(|_| Err(backend::uncertain().into()));
        match result {
            Ok(id) => {
                results.get().init_result().init_value().set_grain_id(id);
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn cancel(
        self: Rc<Self>,
        _: api::backup_restore::CancelParams,
        mut results: api::backup_restore::CancelResults,
    ) -> capnp::Result<()> {
        let repo = self
            .session
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Backup storage unavailable".into()))?;
        // Revoking the receiving row wakes the writer without waiting for its file lock.
        match repo
            .cancel_restore_upload(&self.session.token, &self.id)
            .await
        {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error.into(), results.get().init_result().init_failure())
            }
        }
    }
}

pub(crate) enum RestoreSource {
    Upload(String),
    Transfer(String, crate::repository::TransferCopy),
    Clone(String),
}

pub(crate) async fn restore(session: Session, source: RestoreSource) -> Result<String, Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(backend::unavailable)?;
    let backend = session.backend.as_ref().ok_or_else(backend::unavailable)?;
    refresh_ldap_quota(&session).await?;
    let id = match &source {
        RestoreSource::Upload(id) | RestoreSource::Transfer(id, _) => id.clone(),
        RestoreSource::Clone(grain) => session.prepare_backup(grain).await?,
    };
    let _guard = session.file_jobs.lock(&id).await;
    let plan = match &source {
        RestoreSource::Upload(_) | RestoreSource::Transfer(_, _) => {
            repo.claim_restore(&session.token, &id).await?
        }
        RestoreSource::Clone(_) => match repo.claim_clone(&session.token, &id).await {
            Ok(plan) => plan,
            Err(error) => {
                // Unlike an upload, a private clone archive cannot be retried.
                let _ = repo.abandon_backup(&id).await;
                return Err(error.into());
            }
        },
    };
    let result = async {
        let mut info = backend.restore_backup(&plan).await?;
        if matches!(source, RestoreSource::Clone(_)) {
            info.title = format!("Copy of {}", info.title);
        }
        refresh_ldap_quota(&session).await?;
        let copy = match &source {
            RestoreSource::Transfer(_, copy) => Some(copy),
            _ => None,
        };
        repo.publish_restore(&session.token, &plan, &info, copy)
            .await?;
        Ok(plan.grain_id.clone())
    }
    .await;
    if result.is_err() {
        let _ = repo.abandon_restore_claim(&plan).await;
    }
    result
}

pub async fn upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let result = async {
        if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str())
        {
            return Err((
                StatusCode::FORBIDDEN,
                "Upload must come from this shell.".into(),
            ));
        }
        if !crate::backup::valid_id(&id) {
            return Err((StatusCode::NOT_FOUND, "Upload unavailable.".into()));
        }
        let session = auth::session(&state.auth, &headers).ok_or((
            StatusCode::UNAUTHORIZED,
            "Sign in to upload a backup.".into(),
        ))?;
        let repo = session
            .repository
            .as_ref()
            .ok_or_else(backend::unavailable)?;
        let directory = state.backup_dir.as_ref().ok_or_else(backend::unavailable)?;
        store_upload(
            repo,
            &session.file_jobs,
            directory,
            &session.token,
            &id,
            body,
        )
        .await
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => auth::upload_error(error),
    }
}

pub(crate) async fn store_upload(
    repo: &crate::repository::Repository,
    jobs: &crate::file_jobs::FileJobs,
    directory: &std::path::Path,
    session_token: &str,
    id: &str,
    body: Body,
) -> Result<(), Error> {
    store_upload_until(
        repo,
        jobs,
        directory,
        session_token,
        id,
        body,
        &Default::default(),
    )
    .await
}

pub(crate) async fn store_upload_until(
    repo: &crate::repository::Repository,
    jobs: &crate::file_jobs::FileJobs,
    directory: &std::path::Path,
    session_token: &str,
    id: &str,
    body: Body,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<(), Error> {
    use crate::repository::{BackupState, Error::BackupUnavailable};
    let guard = jobs.try_lock(id).ok_or(BackupUnavailable)?;
    let admission = repo
        .advance_restore(
            session_token,
            id,
            BackupState::AwaitingUpload,
            BackupState::Receiving,
        )
        .await?;
    let result = async {
        // Finish opening the file before racing the network read with cancellation:
        // cleanup must never unlink the path before a pending create opens it.
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|_| backend::unavailable())?;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(id))
            .await
            .map_err(|_| backend::unavailable())?;
        let receive = async {
            let mut stream = body.into_data_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| {
                    (StatusCode::BAD_REQUEST, "Backup upload was interrupted.".to_string())
                })?;
                file.write_all(&chunk).await.map_err(|_| backend::unavailable())?;
            }
            file.sync_all().await.map_err(|_| backend::unavailable())?;
            Ok::<_, Error>(())
        };
        // Bound even a Mongo read in the invalidation watcher by the original deadline.
        let now = mongodb::bson::DateTime::now().timestamp_millis();
        let remaining = admission.deadline.saturating_sub(now).max(0);
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(BackupUnavailable.into()),
            _ = tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)) => return Err(BackupUnavailable.into()),
            reason = repo.wait_upload_end(session_token, id, &admission) => return Err(reason.into()),
            done = receive => done?,
        }
        drop(file);
        repo.advance_restore(session_token, id, BackupState::Receiving, BackupState::Uploaded).await?;
        Ok(())
    }.await;
    drop(guard);
    if result.is_err() {
        let _ = repo.abandon_receiving_upload(id).await;
    }
    result
}
