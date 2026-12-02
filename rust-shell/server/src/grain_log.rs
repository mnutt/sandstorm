//! Owner-only live supervisor output. HTTP owns the reader and the RPC LocalSet owns the watcher.
use crate::{
    auth,
    backend::Backend,
    repository::{GrainStart, NetworkWatch, Observation, Repository},
    AppState,
};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use futures::stream;
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

pub(crate) struct Watch {
    backend: Backend,
    launch: GrainStart,
    ready: oneshot::Sender<()>,
    output: mpsc::Sender<Bytes>,
}

impl Watch {
    pub(crate) async fn run(self) {
        if let Err(error) = self
            .backend
            .watch_grain_log(&self.launch, self.output, self.ready)
            .await
        {
            eprintln!("Rust shell: grain log watcher ended: {error}");
        }
    }
}

type LogState = (auth::Auth, mpsc::Sender<Watch>);

pub(crate) fn routes(auth: &auth::Auth, requests: mpsc::Sender<Watch>) -> Router<AppState> {
    Router::new()
        .route("/api/grains/{id}/log", get(open))
        .with_state((auth.clone(), requests))
}

async fn open(
    State((auth, requests)): State<LogState>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    // Opening a log can wake a grain. Only shell-origin browsers may initiate it.
    if headers
        .get(header::ORIGIN)
        .is_some_and(|o| o.as_bytes() != auth.origin.as_bytes())
        || headers
            .get("sec-fetch-site")
            .is_some_and(|s| !matches!(s.as_bytes(), b"same-origin" | b"none"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(session) = auth::session(&auth, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(repo), Some(backend)) = (session.repository, session.backend) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let launch = match repo.authorized_grain_log(&session.token, &id).await {
        Ok(launch) => launch,
        Err(error) => return auth::error(error.into()),
    };
    let (ready, attached) = oneshot::channel();
    let (output, chunks) = mpsc::channel(1);
    if requests
        .send(Watch {
            backend,
            launch,
            ready,
            output,
        })
        .await
        .is_err()
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if attached.await.is_err() {
        return (
            StatusCode::BAD_GATEWAY,
            "Could not connect to the grain log.",
        )
            .into_response();
    }
    let watch = repo.network_watch(None);
    let changes = watch.changes.subscribe();
    let state = *changes.borrow();
    if !state.ready {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut access = Access {
        repo,
        watch,
        changes,
        epoch: state.epoch,
        expires: 0,
        token: session.token,
        grain: id,
    };
    if let Err(error) = access.verify().await {
        return auth::error(error.into());
    }
    let data = stream::unfold((chunks, access), |(mut chunks, mut access)| async move {
        let bytes = access.read(&mut chunks).await?;
        Some((Ok::<_, Infallible>(bytes), (chunks, access)))
    });
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(data),
    )
        .into_response()
}

// Recheck only changes to this grain, account or login. While a check is in flight,
// leave output in the bounded channel so queued bytes cannot outrun revocation.
struct Access {
    repo: Arc<Repository>,
    watch: Arc<NetworkWatch>,
    changes: watch::Receiver<Observation>,
    epoch: u64,
    expires: i64,
    token: String,
    grain: String,
}

impl Access {
    async fn verify(&mut self) -> Result<(), crate::repository::Error> {
        let state = *self.changes.borrow_and_update();
        if !state.ready || state.epoch != self.epoch {
            return Err(crate::repository::Error::Unavailable);
        }
        self.expires = self
            .watch
            .track(self.repo.check_grain_log_access(&self.token, &self.grain))
            .await?;
        Ok(())
    }

    async fn read(&mut self, chunks: &mut mpsc::Receiver<Bytes>) -> Option<Bytes> {
        loop {
            let left = self
                .expires
                .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis());
            if left <= 0 {
                return None;
            }
            tokio::select! {
                biased;
                _ = tokio::time::sleep(Duration::from_millis(left as u64)) => return None,
                change = self.changes.changed() => {
                    change.ok()?;
                    self.verify().await.ok()?;
                }
                chunk = chunks.recv() => return chunk,
            }
        }
    }
}
