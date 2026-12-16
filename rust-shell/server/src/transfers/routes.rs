use super::*;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, Method},
    routing::{delete, get, post},
    Router,
};

type Sender = mpsc::Sender<Request>;
pub(crate) fn routes(auth: &auth::Auth, requests: Sender) -> Router<crate::AppState> {
    Router::new()
        .route(
            "/transfers/control",
            post(control).with_state((auth.clone(), requests.clone())),
        )
        .route("/transfers/list", get(list))
        .route("/transfers/prepare/{grain}", post(prepare))
        .route("/transfers/cancel", delete(cancel))
        .route("/downloadBackup/{file}", get(download))
        .with_state(requests)
}

async fn dispatch(sender: Sender, operation: Operation) -> Result<Response> {
    let (send, recv) = oneshot::channel();
    sender
        .try_send(Request(operation, send))
        .map_err(|_| unavailable())?;
    recv.await.map_err(|_| unavailable())
}
async fn control(
    State((auth, sender)): State<(auth::Auth, Sender)>,
    headers: HeaderMap,
    Json(action): Json<Command>,
) -> Result<Response> {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(auth.origin.as_str()) {
        return Err(forbidden());
    }
    let session = auth::session(&auth, &headers).ok_or_else(forbidden)?;
    let account = headers
        .get("x-sandstorm-account")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(forbidden)?;
    dispatch(
        sender,
        Operation::Control(Box::new(session), account.to_owned(), action),
    )
    .await
}
fn authorization(headers: &HeaderMap) -> Result<String> {
    let (kind, token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .ok_or_else(forbidden)?;
    if !kind.eq_ignore_ascii_case("bearer") || !auth::valid(token) {
        return Err(forbidden());
    }
    Ok(token_hash(token))
}
async fn list(State(sender): State<Sender>, headers: HeaderMap) -> Result<Response> {
    dispatch(sender, Operation::List(authorization(&headers)?)).await
}
async fn prepare(
    State(sender): State<Sender>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    dispatch(sender, Operation::Prepare(authorization(&headers)?, id)).await
}
async fn cancel(State(sender): State<Sender>, headers: HeaderMap) -> Result<Response> {
    dispatch(sender, Operation::Revoke(authorization(&headers)?)).await
}
async fn download(
    State(sender): State<Sender>,
    method: Method,
    Path(file): Path<String>,
) -> Result<Response> {
    if method != Method::GET {
        return Err((StatusCode::METHOD_NOT_ALLOWED, "Use GET.".into()));
    }
    dispatch(sender, Operation::Download(file)).await
}
