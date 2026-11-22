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
async fn refresh_ldap_quota(session: &Session) -> Result<(), Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(backend::unavailable)?;
    if repo.restore_needs_ldap_refresh(&session.token).await? {
        session
            .call("refreshLdapQuota", serde_json::json!({}))
            .await?;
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
        let result = tokio::task::spawn_local(async move { restore(session, id).await })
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
        let _guard = self.session.file_jobs.lock(&self.id).await;
        // The capability was minted for this account; reauthorize before changing
        // its private record. It cannot name another account's upload.
        match self.session.info().await {
            Ok(_) => match repo.abandon_backup(&self.id).await {
                Ok(()) => {
                    results.get().init_result().init_value();
                    Ok(())
                }
                Err(error) => crate::workflow::failure(
                    error.into(),
                    results.get().init_result().init_failure(),
                ),
            },
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
}
async fn restore(session: Session, id: String) -> Result<String, Error> {
    let repo = session
        .repository
        .as_ref()
        .ok_or_else(backend::unavailable)?;
    let backend = session.backend.as_ref().ok_or_else(backend::unavailable)?;
    refresh_ldap_quota(&session).await?;
    let _guard = session.file_jobs.lock(&id).await;
    let plan = repo.claim_restore(&session.token, &id).await?;
    let result = async {
        let info = backend.restore_backup(&plan).await?;
        refresh_ldap_quota(&session).await?;
        repo.publish_restore(&session.token, &plan, &info).await?;
        Ok(plan.grain_id.clone())
    }
    .await;
    if result.is_err() {
        let _ = repo.abandon_backup(&id).await;
    }
    result
}

pub async fn upload(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let mut stream = body.into_data_stream();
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
        let _guard = session.file_jobs.lock(&id).await;
        repo.advance_restore(
            &session.token,
            &id,
            crate::repository::BackupState::AwaitingUpload,
            crate::repository::BackupState::Receiving,
        )
        .await?;
        let result = async {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|_| backend::unavailable())?;
            // Write the final path exactly once. Cleanup can unlink an interrupted
            // upload; there is no late rename that could recreate an expired file.
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(directory.join(&id))
                .await
                .map_err(|_| backend::unavailable())?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| {
                    (
                        StatusCode::BAD_REQUEST,
                        "Backup upload was interrupted.".into(),
                    )
                })?;
                file.write_all(&chunk)
                    .await
                    .map_err(|_| backend::unavailable())?;
            }
            file.sync_all().await.map_err(|_| backend::unavailable())?;
            drop(file);
            repo.advance_restore(
                &session.token,
                &id,
                crate::repository::BackupState::Receiving,
                crate::repository::BackupState::Uploaded,
            )
            .await?;
            Ok::<_, Error>(())
        }
        .await;
        if result.is_err() {
            let _ = repo.abandon_backup(&id).await;
        }
        result
    }
    .await;
    // The gateway reuses its upstream HTTP connection, so rejected bodies must
    // be drained too. Never buffer the archive or impose an additional size cap.
    while stream.next().await.is_some() {}
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => auth::error(error),
    }
}
