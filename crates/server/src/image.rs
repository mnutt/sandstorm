//! Public immutable images, including icons for anonymous shared-grain viewers.
//! SVG documents are sandboxed by the outer response-policy middleware.
use crate::{auth, repository::ImageKind, AppState};
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};

pub async fn avatar(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    serve(&state, &id, ImageKind::Avatar).await
}
pub async fn icon(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    serve(&state, &id, ImageKind::Icon).await
}
async fn serve(state: &AppState, id: &str, kind: ImageKind) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match repo.image_asset(id, kind).await {
        Ok(Some(image)) => {
            let mut response = (
                [
                    (header::CONTENT_TYPE, image.mime_type),
                    (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                ],
                image.content,
            )
                .into_response();
            if image.gzip {
                response
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
            }
            response
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => auth::error(error.into()),
    }
}
