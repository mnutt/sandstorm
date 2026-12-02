//! Host-issued bootstrap authority, exposed only on the standalone shell's primary origin.
use crate::{
    auth,
    repository::{self, Repository},
    AppState,
};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

const COOKIE: &str = "__Host-sandstorm-setup";

fn lock_token(dir: &Path, token: &str) -> Result<File, repository::Error> {
    use repository::Error;
    if token.len() != 40
        || !token
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(Error::Unauthorized);
    }
    let lock = File::open(dir).map_err(|_| Error::Unavailable)?;
    lock.try_lock().map_err(|_| Error::Unavailable)?;
    let path = dir.join("adminToken");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| Error::Unauthorized)?;
    let meta = file.metadata().map_err(|_| Error::Unavailable)?;
    if !meta.is_file()
        || meta.len() != 40
        || !meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(15 * 60))
    {
        return Err(Error::Unauthorized);
    }
    let mut actual = String::new();
    file.take(41)
        .read_to_string(&mut actual)
        .map_err(|_| Error::Unauthorized)?;
    if repository::token_hash(&actual) != repository::token_hash(token) {
        return Err(Error::Unauthorized);
    }
    Ok(lock)
}

fn consume_token(dir: &Path, lock: File) -> Result<(), repository::Error> {
    fs::remove_file(dir.join("adminToken"))
        .and_then(|()| lock.sync_all())
        .map_err(|_| repository::Error::Unavailable)
}

pub(crate) fn routes(state: &AppState) -> axum::Router<AppState> {
    use axum::{routing::post, Router};
    let Some(repo) = state.auth.repository.clone() else {
        return Router::new();
    };
    if state.origin != state.auth.main_origin || std::env::var_os("RUST_SHELL_CLI_SOCKET").is_none()
    {
        return Router::new();
    }
    Router::new()
        .route("/setup/redeem", post(redeem))
        .route("/setup/status", post(status))
        .route("/setup/provider", post(configure))
        .route("/setup/claim", post(claim))
        .with_state(SetupState {
            repo,
            dev: state.auth.allow_dev_accounts,
            origin: state.origin.clone(),
        })
}

#[derive(Clone)]
struct SetupState {
    repo: std::sync::Arc<Repository>,
    dev: bool,
    origin: String,
}

impl SetupState {
    fn accepts(&self, headers: &HeaderMap) -> bool {
        headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) == Some(self.origin.as_str())
    }
}

#[derive(Deserialize)]
struct Redemption {
    token: String,
}
async fn redeem(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(input): Json<Redemption>,
) -> Response {
    if !state.accepts(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let guard =
        tokio::task::spawn_blocking(move || lock_token(Path::new("/var/sandstorm"), &input.token))
            .await;
    let lock = match guard {
        Ok(Ok(lock)) => lock,
        Ok(Err(e)) => return auth::error(e.into()),
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    // Keep the issuer lock until Mongo has answered even if the HTTP caller disconnects.
    // Only a caller still waiting for the result consumes the host token.
    let issued = tokio::spawn(async move {
        let token = state.repo.issue_setup_session().await?;
        Ok::<_, repository::Error>((token, lock))
    })
    .await;
    match issued {
        Ok(Ok((token, lock))) => {
            if !matches!(
                tokio::task::spawn_blocking(move || consume_token(
                    Path::new("/var/sandstorm"),
                    lock
                ))
                .await,
                Ok(Ok(()))
            ) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let mut res = StatusCode::NO_CONTENT.into_response();
            auth::set_cookie(&mut res, COOKIE, &token, 86400);
            res
        }
        Ok(Err(e)) => auth::error(e.into()),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn status(State(state): State<SetupState>, headers: HeaderMap) -> Response {
    if !state.accepts(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token) = auth::cookie(&headers, COOKIE) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(e) = state.repo.check_setup(&token).await {
        return auth::error(e.into());
    }
    let opts = match state.repo.login_options(state.dev).await {
        Ok(o) => o,
        Err(e) => return auth::error(e.into()),
    };
    let account = match auth::cookie(&headers, auth::SESSION) {
        Some(login) => match state.repo.setup_account(&login).await {
            Ok(account) => Some(account),
            Err(repository::Error::Unauthorized) => None,
            Err(e) => return auth::error(e.into()),
        },
        None => None,
    };
    Json(json!({"account":account,"providers":opts})).into_response()
}

async fn configure(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(input): Json<repository::setup::Provider>,
) -> Response {
    if !state.accepts(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token) = auth::cookie(&headers, COOKIE) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.repo.configure_setup(&token, input).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => auth::error(e.into()),
    }
}
#[derive(Deserialize)]
struct Claim {
    account: String,
}
async fn claim(
    State(state): State<SetupState>,
    headers: HeaderMap,
    Json(input): Json<Claim>,
) -> Response {
    if !state.accepts(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (Some(setup), Some(login)) = (
        auth::cookie(&headers, COOKIE),
        auth::cookie(&headers, auth::SESSION),
    ) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match state.repo.claim_setup(&setup, &login, &input.account).await {
        Ok(()) => {
            let mut res = StatusCode::NO_CONTENT.into_response();
            auth::set_cookie(&mut res, COOKIE, "", 0);
            res
        }
        Err(e) => auth::error(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redemption_checks_age_and_consumes_the_current_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("adminToken");
        let token = "a".repeat(40);
        fs::write(&path, &token).unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(901))
            .unwrap();
        assert!(matches!(
            lock_token(dir.path(), &token),
            Err(repository::Error::Unauthorized)
        ));
        fs::write(&path, &token).unwrap();
        assert!(matches!(
            lock_token(dir.path(), &"b".repeat(40)),
            Err(repository::Error::Unauthorized)
        ));
        let guard = lock_token(dir.path(), &token).unwrap();
        assert!(path.exists());
        assert!(File::open(dir.path()).unwrap().try_lock().is_err());
        drop(guard); // Session issuance failed; the original token remains usable.
        let guard = lock_token(dir.path(), &token).unwrap();
        consume_token(dir.path(), guard).unwrap();
        assert!(!path.exists());
        assert!(matches!(
            lock_token(dir.path(), &token),
            Err(repository::Error::Unauthorized)
        ));
    }
}
