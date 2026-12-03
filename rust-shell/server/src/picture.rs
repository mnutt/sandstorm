//! HTTP bytes stay outside the RPC/profile model. The upload is session-bound and
//! same-origin, with the existing image size/type rules enforced by the repository.
use crate::{auth, AppState};
use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::StreamExt;

#[derive(serde::Deserialize)]
pub struct Upload {
    account: String,
}

pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(upload): Query<Upload>,
    body: Body,
) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str()) {
        return auth::upload_error((StatusCode::FORBIDDEN, "Invalid upload origin.".into()));
    }
    let Some(session) = auth::session(&state.auth, &headers) else {
        return auth::upload_error((
            StatusCode::UNAUTHORIZED,
            "Sign in to upload a picture.".into(),
        ));
    };
    let Some(repo) = &session.repository else {
        return auth::upload_error(crate::backend::unavailable().into());
    };
    match repo.session(&session.token).await {
        Ok(info) if info.account.key == upload.account => {}
        Ok(_) => return auth::upload_error((StatusCode::FORBIDDEN, "Account changed.".into())),
        Err(error) => return auth::upload_error(error.into()),
    }
    let content = match read_picture(body).await {
        Ok(content) => content,
        Err(message) => return auth::upload_error((StatusCode::BAD_REQUEST, message.into())),
    };
    match repo.update_picture(&session.token, content).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => auth::error(error.into()),
    }
}

pub(crate) async fn read_picture(body: Body) -> Result<Vec<u8>, &'static str> {
    let mut stream = body.into_data_stream();
    let mut content = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "Could not read the uploaded image.")?;
        if chunk.len() > 65536 - content.len() {
            return Err("Picture too large; please use an image under 64 KiB.");
        }
        content.extend_from_slice(&chunk);
    }
    Ok(content)
}
