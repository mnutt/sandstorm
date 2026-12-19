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
            .watch_grain_log(
                &self.launch,
                self.output,
                self.ready,
                Duration::from_secs(60),
            )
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
    open_authorized(repo, backend, session.token, id, requests).await
}

async fn open_authorized(
    repo: Arc<Repository>,
    backend: Backend,
    token: String,
    id: String,
    requests: mpsc::Sender<Watch>,
) -> Response {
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
        token,
        grain: id,
    };
    if let Err(error) = access.verify().await {
        return auth::error(error.into());
    }
    let (output, mut chunks) = mpsc::channel(1);
    let repo = access.repo.clone();
    let token = access.token.clone();
    let grain = access.grain.clone();
    let setup = async move {
        let (launch, title) = repo
            .authorized_grain_log(&token, &grain)
            .await
            .map_err(|error| auth::error(error.into()))?;
        let (ready, attached) = oneshot::channel();
        requests
            .send(Watch {
                backend,
                launch,
                ready,
                output,
            })
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        attached.await.map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "Could not connect to the grain log.",
            )
                .into_response()
        })?;
        Ok(title)
    };
    // Own the setup inputs independently so authorization can be monitored throughout.
    let Some(result) = access.while_authorized(setup).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let title = match result {
        Ok(title) => title,
        Err(response) => return response,
    };
    // Keep the byte stream unchanged. Titles can contain Unicode and control characters.
    let title = percent_encoding::utf8_percent_encode(&title, percent_encoding::NON_ALPHANUMERIC)
        .to_string();
    let (demand, mut requests) = mpsc::channel::<oneshot::Sender<Bytes>>(1);
    let (cancel, closed) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let serve = async {
            while let Some(reply) = requests.recv().await {
                let Some(bytes) = chunks.recv().await else {
                    break;
                };
                if reply.send(bytes).is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            biased;
            _ = closed => (),
            _ = access.while_authorized(serve) => (),
        }
    });
    let data = stream::unfold((demand, cancel), |(demand, cancel)| async move {
        let (reply, bytes) = oneshot::channel();
        demand.send(reply).await.ok()?;
        Some((Ok::<_, Infallible>(bytes.await.ok()?), (demand, cancel)))
    });
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::HeaderName::from_static("sandstorm-grain-title"),
                title.as_str(),
            ),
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
        self.expires = self
            .watch
            .stable_read(&mut self.changes, self.epoch, || {
                self.repo.check_grain_log_access(&self.token, &self.grain)
            })
            .await?;
        Ok(())
    }

    async fn while_authorized<F: std::future::Future>(&mut self, work: F) -> Option<F::Output> {
        tokio::pin!(work);
        loop {
            let left = self
                .expires
                .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis());
            if left <= 0 {
                return None;
            }
            let deadline = tokio::time::Instant::now() + Duration::from_millis(left as u64);
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return None,
                change = self.changes.changed() => {
                    change.ok()?;
                    tokio::time::timeout_at(deadline, self.verify()).await.ok()?.ok()?;
                }
                result = &mut work => return Some(result),
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn check_idle_revocation(
    repo: Arc<Repository>,
    token: String,
    revoke: impl std::future::Future<Output = ()>,
) {
    let (requests, mut work) = mpsc::channel(2);
    let open = || {
        tokio::spawn(open_authorized(
            repo.clone(),
            Backend::new("unused".into()),
            token.clone(),
            "example".into(),
            requests.clone(),
        ))
    };
    let first = open();
    let attached = work.recv().await.unwrap();
    attached.ready.send(()).unwrap();
    let idle_body = first.await.unwrap();
    assert_eq!(idle_body.status(), StatusCode::OK);

    let second = open();
    let mut pending = work.recv().await.unwrap();
    revoke.await;
    // No HTTP body poll, backend reply, or client disconnect drives these closures.
    attached.output.closed().await;
    pending.ready.closed().await;
    assert_eq!(second.await.unwrap().status(), StatusCode::FORBIDDEN);
    drop(idle_body);
}
