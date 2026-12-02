//! The custom origin gets a grain viewer and one domain-bound shared capability.
use crate::repository::LOGIN_LIFETIME_SECONDS;
use crate::{repository::Repository, transport, AppState};
use axum::{
    extract::{ws::WebSocketUpgrade, Extension, Request, State},
    http::{header, uri::Authority, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::{path::Path, sync::Arc};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub(crate) struct Viewer {
    primary: String,
    repo: Arc<Repository>,
    routes: Router,
}

pub(crate) fn viewer(state: &AppState, assets: &Path) -> Option<Viewer> {
    let repo = state.auth.repository.clone()?;
    let routes = Router::new()
        .route("/_sandstorm/viewer/rpc", get(upgrade))
        .route("/_sandstorm/viewer/login", get(start))
        .route("/_sandstorm/viewer/complete", get(complete))
        .route("/_sandstorm/viewer/logout", axum::routing::post(logout))
        .nest_service(
            "/_sandstorm/viewer/assets",
            ServeDir::new(assets.join("_sandstorm/viewer/assets")),
        )
        .fallback_service(ServeFile::new(assets.join("standalone.html")))
        .with_state(state.clone());
    Some(Viewer {
        primary: state.host.clone(),
        repo,
        routes,
    })
}

#[derive(Clone)]
struct Domain {
    host: String,
    origin: String,
}

pub(crate) async fn dispatch(
    State(viewer): State<Viewer>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(host) = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if host == viewer.primary {
        return next.run(request).await;
    }
    let Ok(authority) = host.parse::<Authority>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if host.contains('@') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let hostname = authority.host().to_ascii_lowercase();
    match viewer.repo.is_standalone_domain(&hostname).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return crate::auth::error(e.into()),
    }
    let canonical_port = viewer
        .primary
        .parse::<Authority>()
        .ok()
        .and_then(|h| h.port_u16())
        .unwrap_or(443);
    if authority.port_u16().unwrap_or(443) != canonical_port {
        return StatusCode::FORBIDDEN.into_response();
    }
    let domain = Domain {
        origin: format!("https://{authority}"),
        host: hostname,
    };
    request.extensions_mut().insert(domain);
    let mut response = viewer.routes.oneshot(request).await.unwrap();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; connect-src 'self'; frame-src https:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn upgrade(
    State(state): State<AppState>,
    Extension(domain): Extension<Domain>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(&domain.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(repo) = state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let key = match repo.standalone_token(&domain.host).await {
        Ok(Some(key)) => key,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return crate::auth::error(e.into()),
    };
    let auth = match crate::auth::cookie(&headers, COOKIE) {
        Some(browser) => match repo
            .standalone_binding(&domain.origin, &browser, &key, &grant_secrets(&headers))
            .await
        {
            Ok(binding) => binding,
            Err(e) => return crate::auth::error(e.into()),
        },
        None => None,
    };
    let (cookie, login_key) = auth.unzip();
    let binding = crate::shared::StandaloneBinding {
        domain: domain.host,
        token_hash: crate::repository::token_hash(&key),
        cookie,
        login_key,
    };
    ws.max_message_size(transport::MAX_MESSAGE)
        .max_frame_size(transport::MAX_MESSAGE)
        .on_upgrade(move |socket| async move {
            let _ = state
                .sockets
                .send((
                    socket,
                    None,
                    Some(crate::SharedConnection {
                        repo,
                        origin: domain.origin,
                        standalone: Some(binding),
                    }),
                ))
                .await;
        })
}

const COOKIE: &str = "__Host-sandstorm-standalone";
const FLOW: &str = "__Host-sandstorm-standalone-flow";
fn flow_cookie(id: &str) -> String {
    format!("{FLOW}-{id}")
}
const GRANT: &str = "__Host-sandstorm-standalone-grant";

fn grant_cookie(id: &str) -> String {
    format!("{GRANT}-{id}")
}

fn attempt_cookies<'a>(
    headers: &'a HeaderMap,
    prefix: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(move |(name, _)| {
            name.strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('-'))
                .is_some_and(crate::auth::valid)
        })
}

fn grant_secrets(headers: &HeaderMap) -> Vec<String> {
    attempt_cookies(headers, GRANT)
        .filter(|(_, v)| crate::auth::valid(v))
        .map(|(_, v)| v.to_owned())
        .collect()
}

fn clear_attempt_cookies(response: &mut Response, headers: &HeaderMap, prefix: &str) {
    for (name, _) in attempt_cookies(headers, prefix) {
        crate::auth::set_cookie(response, name, "", 0);
    }
}
const APPROVE: &str = "/_sandstorm/standalone/authorize";

#[derive(serde::Deserialize)]
struct ReturnPath {
    #[serde(default)]
    path: String,
}

async fn start(
    State(state): State<AppState>,
    Extension(domain): Extension<Domain>,
    headers: HeaderMap,
    axum::extract::Query(return_to): axum::extract::Query<ReturnPath>,
) -> Response {
    let path = return_to.path.as_str();
    let path = if path.starts_with('/')
        && !path.starts_with("//")
        && !path.starts_with("/_sandstorm/")
        && !path.contains(['\\', '\r', '\n'])
    {
        path
    } else {
        "/"
    };
    let Ok(target) = reqwest::Url::parse(&format!("{}{path}", domain.origin)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = target.as_str().strip_prefix(&domain.origin).unwrap_or("/");
    let Some(repo) = state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let browser = match crate::auth::cookie(&headers, COOKIE) {
        Some(browser) => browser,
        None => match crate::auth::secret() {
            Ok(browser) => browser,
            Err(status) => return status.into_response(),
        },
    };
    match repo
        .start_standalone_login(&domain.host, &domain.origin, path, &browser)
        .await
    {
        Ok(nonce) => {
            let mut r = axum::response::Redirect::to(&format!(
                "{}{APPROVE}?id={}",
                state.origin,
                crate::repository::hash(&nonce)
            ))
            .into_response();
            crate::auth::set_cookie(
                &mut r,
                &flow_cookie(&crate::repository::hash(&nonce)),
                &nonce,
                300,
            );
            crate::auth::set_cookie(&mut r, COOKIE, &browser, LOGIN_LIFETIME_SECONDS);
            r
        }
        Err(e) => crate::auth::error(e.into()),
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct Attempt {
    id: String,
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) async fn confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Attempt>,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let attempt = match repo.standalone_attempt(&q.id).await {
        Ok(a) => a,
        Err(e) => return crate::auth::error(e.into()),
    };
    if let Some(session) = crate::auth::session(&state.auth, &headers) {
        match session.info().await {
            Ok(info) => return axum::response::Html(format!(r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="referrer" content="same-origin"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Share your Sandstorm identity</title><main><h1>Share your Sandstorm identity?</h1><p>{} will see you as {}.</p><form method="post"><input type="hidden" name="id" value="{}"><button>Continue to grain</button></form></main></html>"#,escape(&attempt.origin),escape(&info.account.name),escape(&q.id))).into_response(),
            Err((StatusCode::UNAUTHORIZED,_)) => {},
            Err(e) => return crate::auth::error(e),
        }
    }
    axum::response::Redirect::to(&format!("/login?standalone={}", q.id)).into_response()
}

pub(crate) async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Form(q): axum::Form<Attempt>,
) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&state.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(session) = crate::auth::session(&state.auth, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(repo) = &state.auth.repository else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match repo.approve_standalone(&q.id, &session.token).await {
        Ok((origin, code)) => axum::response::Redirect::to(&format!(
            "{origin}/_sandstorm/viewer/complete?code={code}&id={}",
            q.id
        ))
        .into_response(),
        Err(e) => crate::auth::error(e.into()),
    }
}

#[derive(serde::Deserialize)]
struct Exchange {
    id: Option<String>,
    code: String,
}

async fn complete(
    State(state): State<AppState>,
    Extension(domain): Extension<Domain>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Exchange>,
) -> Response {
    let Some(repo) = state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let legacy = crate::auth::cookie(&headers, FLOW);
    let id =
        q.id.or_else(|| legacy.as_deref().map(crate::repository::hash));
    let Some(id) = id.filter(|id| crate::auth::valid(id)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut flow = flow_cookie(&id);
    let nonce = match crate::auth::cookie(&headers, &flow) {
        Some(nonce) => nonce,
        None => match legacy {
            Some(nonce) if crate::repository::hash(&nonce) == id => {
                flow = FLOW.to_owned();
                nonce
            }
            _ => return StatusCode::FORBIDDEN.into_response(),
        },
    };
    if crate::repository::hash(&nonce) != id {
        return StatusCode::FORBIDDEN.into_response();
    }
    let browser = match crate::auth::cookie(&headers, COOKIE) {
        Some(browser) => browser,
        None if flow == FLOW => match crate::auth::secret() {
            Ok(browser) => browser,
            Err(status) => return status.into_response(),
        },
        None => return StatusCode::FORBIDDEN.into_response(),
    };
    if flow == FLOW {
        // The preceding release set only a flow cookie at the beginning of consent.
        if let Err(e) = repo
            .prepare_standalone_browser(&domain.origin, &browser)
            .await
        {
            return crate::auth::error(e.into());
        }
    }
    match repo
        .complete_standalone(
            &domain.origin,
            &nonce,
            &q.code,
            &browser,
            &grant_secrets(&headers),
        )
        .await
    {
        Ok((cookie, path)) => {
            let mut r =
                axum::response::Redirect::to(&format!("{}{path}", domain.origin)).into_response();
            clear_attempt_cookies(&mut r, &headers, GRANT);
            if flow == FLOW {
                crate::auth::set_cookie(&mut r, COOKIE, &browser, LOGIN_LIFETIME_SECONDS);
            }
            crate::auth::set_cookie(&mut r, &grant_cookie(&id), &cookie, LOGIN_LIFETIME_SECONDS);
            crate::auth::set_cookie(&mut r, &flow, "", 0);
            r
        }
        Err(e) => crate::auth::error(e.into()),
    }
}

async fn logout(
    State(state): State<AppState>,
    Extension(domain): Extension<Domain>,
    headers: HeaderMap,
) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&domain.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(repo) = state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if let Some(cookie) = crate::auth::cookie(&headers, COOKIE) {
        if let Err(e) = repo
            .end_standalone_login(&domain.origin, &cookie, &grant_secrets(&headers))
            .await
        {
            return crate::auth::error(e.into());
        }
    }
    let mut r = axum::response::Redirect::to("/").into_response();
    crate::auth::set_cookie(&mut r, COOKIE, "", 0);
    crate::auth::set_cookie(&mut r, FLOW, "", 0);
    clear_attempt_cookies(&mut r, &headers, FLOW);
    clear_attempt_cookies(&mut r, &headers, GRANT);
    r
}
