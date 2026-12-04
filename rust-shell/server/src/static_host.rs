//! Public, cookie-independent content for the wildcard static host. Dispatch by
//! authority before shell routing so arbitrary asset types never share its origin.
use crate::repository::{public_identicon, Repository};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

pub(crate) async fn dispatch(
    State((host, repo)): State<(Arc<str>, Arc<Repository>)>,
    request: Request,
    next: Next,
) -> Response {
    if !request
        .headers()
        .get(header::HOST)
        .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(host.as_bytes()))
    {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let mut response = match parts.method {
        Method::GET | Method::HEAD => serve(&repo, &parts).await,
        Method::POST => upload(&repo, parts.uri.path(), body).await,
        Method::OPTIONS => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, HEAD, POST, OPTIONS"),
            );
            headers.insert(
                header::ACCESS_CONTROL_MAX_AGE,
                HeaderValue::from_static("3600"),
            );
            if let Some(value) = parts.headers.get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value.clone());
            }
            response
        }
        _ => (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD, POST, OPTIONS")],
        )
            .into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if matches!(response.status(), StatusCode::OK | StatusCode::NOT_MODIFIED) {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
        response
            .headers_mut()
            .insert(header::ETAG, HeaderValue::from_static("\"permanent\""));
    }
    response
}

async fn serve(repo: &Repository, request: &axum::http::request::Parts) -> Response {
    let conditional = request
        .headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|tag| matches!(tag.as_bytes(), b"permanent" | b"\"permanent\""));
    let path = request.uri.path().strip_prefix('/').unwrap_or_default();
    let (mime, encoding, length, body) = if let Some(hash) = path.strip_prefix("identicon/") {
        if hash.contains('/') || hash.is_empty() {
            return StatusCode::NOT_FOUND.into_response();
        }
        if conditional {
            return StatusCode::NOT_MODIFIED.into_response();
        }
        let size = request
            .uri
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("s=")))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|s| *s != 0)
            .unwrap_or(64);
        let bytes = public_identicon(hash, size).into_bytes();
        (
            HeaderValue::from_static("image/svg+xml"),
            None,
            bytes.len(),
            Body::from(bytes),
        )
    } else if !path.is_empty() && !path.contains('/') {
        if conditional {
            return match repo.public_asset_exists(path).await {
                Ok(true) => StatusCode::NOT_MODIFIED.into_response(),
                Ok(false) => StatusCode::NOT_FOUND.into_response(),
                Err(e) => crate::auth::error(e.into()),
            };
        }
        let asset = match repo.public_asset(path, request.method == Method::GET).await {
            Ok(Some(asset)) => asset,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return crate::auth::error(e.into()),
        };
        let Ok(mime) = HeaderValue::from_str(&asset.mime_type) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let encoding = match asset.encoding.as_deref() {
            None => None,
            Some("gzip") => Some(HeaderValue::from_static("gzip")),
            Some(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        (
            mime,
            encoding,
            asset.length,
            asset
                .content
                .map_or_else(Body::empty, |content| Body::from(content.bytes)),
        )
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::new(if request.method == Method::HEAD {
        Body::empty()
    } else {
        body
    });
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, length.into());
    headers.insert(header::CONTENT_TYPE, mime);
    if let Some(encoding) = encoding {
        headers.insert(header::CONTENT_ENCODING, encoding);
    }
    response
}

async fn upload(repo: &Repository, path: &str, body: Body) -> Response {
    let Some(id) = path
        .strip_prefix('/')
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // A one-use token is spent even when the subsequent image is invalid.
    let target = match repo.consume_picture_upload(id).await {
        Ok(Some(target)) => target,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return crate::auth::error(e.into()),
    };
    let content = match crate::picture::read_picture(body).await {
        Ok(bytes) => bytes,
        Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };
    match repo.finish_picture_upload(&target, &content).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => crate::auth::error(e.into()),
    }
}
