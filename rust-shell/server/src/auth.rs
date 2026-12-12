use crate::repository::LOGIN_LIFETIME_SECONDS;
use crate::{bridge::Bridge, session::Session, AppState};
use axum::{
    extract::{Form, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;

pub(crate) const SESSION: &str = "__Host-sandstorm-rust-session";
const HANDOFF: &str = "__Host-sandstorm-rust-handoff";
const FLOW: &str = "__Host-sandstorm-rust-flow";

#[derive(Clone)]
pub struct Auth {
    pub github: crate::oauth::Service,
    pub google: crate::oauth::Service,
    pub oidc: crate::oauth::Service,
    pub origin: String,
    pub file_jobs: std::sync::Arc<crate::file_jobs::FileJobs>,
    pub backend: Option<crate::backend::Backend>,
    pub repository: Option<std::sync::Arc<crate::repository::Repository>>,
    pub bridge: Option<Bridge>,
    pub main_url: String,
    pub allow_dev_accounts: bool,
    pub main_origin: String,
}

impl Auth {
    pub fn is_fixture(&self) -> bool {
        self.repository.is_none() && self.bridge.is_none()
    }
}

pub(crate) fn secret() -> Result<String, StatusCode> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn single_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|v| v.trim().split_once('='))
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value);
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    single_cookie(headers, name)
        .filter(|value| valid(value))
        .map(str::to_owned)
}

pub(crate) fn set_cookie(response: &mut Response, name: &str, value: &str, age: u32) {
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={age}"
        ))
        .unwrap(),
    );
}

pub fn error((status, message): crate::application_error::Error) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// An upload rejection may leave part of an HTTP/1 request unread.
pub fn upload_error(reason: crate::application_error::Error) -> Response {
    let mut response = error(reason);
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

pub fn session(auth: &Auth, headers: &HeaderMap) -> Option<Session> {
    if auth.is_fixture() {
        return None;
    }
    Some(Session {
        github: auth.github.clone(),
        google: auth.google.clone(),
        oidc: auth.oidc.clone(),
        origin: auth.origin.clone(),
        file_jobs: auth.file_jobs.clone(),
        backend: auth.backend.clone(),
        repository: auth.repository.clone(),
        bridge: auth.bridge.clone(),
        token: cookie(headers, SESSION)?,
    })
}

pub(crate) async fn expire_resume_tokens(repo: std::sync::Arc<crate::repository::Repository>) {
    use std::time::Duration;
    loop {
        let delay = match repo.expire_resume_tokens().await {
            Ok(()) => Duration::from_secs(24 * 60 * 60),
            Err(error) => {
                eprintln!("Could not expire account resume tokens: {error}");
                Duration::from_secs(60)
            }
        };
        tokio::time::sleep(delay).await;
    }
}

pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if state.auth.is_fixture() {
        return Json(json!({ "fixture": true, "account": null })).into_response();
    }
    let Some(session) = session(&state.auth, &headers) else {
        return error((StatusCode::UNAUTHORIZED, "Sign in with Sandstorm.".into()));
    };
    match session.info().await {
        Ok(info) => {
            let mut value = json!(info);
            value["fixture"] = json!(false);
            value["hasMainShell"] = json!(state.origin != state.auth.main_origin);
            Json(value).into_response()
        }
        Err(err) => error(err),
    }
}

pub async fn options(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let flow = match cookie(&headers, FLOW).map(Ok).unwrap_or_else(secret) {
        Ok(value) => value,
        Err(status) => return status.into_response(),
    };
    let options = match (&state.auth.repository, &state.auth.bridge) {
        (Some(repo), _) => repo
            .login_options(state.auth.allow_dev_accounts)
            .await
            .map_err(Into::into),
        (None, Some(bridge)) => match bridge
            .call(
                "nativeAuth",
                json!({"operation":"options","data":{},"flow":flow}),
            )
            .await
        {
            Ok(value) => {
                serde_json::from_value::<crate::read_model::LoginOptions>(value).map_err(|_| {
                    (
                        StatusCode::BAD_GATEWAY,
                        "Invalid sign-in options response.".into(),
                    )
                })
            }
            Err(error) => Err(error),
        },
        (None, None) => return StatusCode::NOT_FOUND.into_response(),
    };
    match options {
        Ok(value) => {
            let mut value = json!(value);
            value["hasMainShell"] = json!(state.origin != state.auth.main_origin);
            let mut response = Json(value).into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            set_cookie(&mut response, FLOW, &flow, 600);
            response
        }
        Err(err) => error(err),
    }
}

#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum LoginOperation {
    SendEmail,
    Email,
    Dev,
    Ldap,
    SamlStart,
    SamlFinish,
    SamlCancel,
    OauthStart,
    OauthFinish,
    OauthCancel,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
pub struct NativeLogin {
    operation: LoginOperation,
    data: serde_json::Value,
}

pub async fn native_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<NativeLogin>,
) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(flow) = cookie(&headers, FLOW) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    use LoginOperation::*;
    let previous = cookie(&headers, SESSION);
    let result = match (&state.auth.repository, input.operation) {
        (_, Unknown) => return StatusCode::BAD_REQUEST.into_response(),
        (Some(repo), OauthStart | OauthFinish | OauthCancel) => {
            native_oauth(&state.auth, repo, &input, &flow, previous).await
        }
        (Some(repo), SamlStart | SamlFinish | SamlCancel) => {
            saml_login(repo, &state.origin, &input, &flow, previous).await
        }
        (Some(repo), SendEmail | Email | Dev | Ldap) => {
            native_sign_in(&state.auth, repo.clone(), &input, previous).await
        }
        (None, _) => legacy_native_login(&state.auth, &input, &flow, previous).await,
    };
    match result {
        Ok(value) => {
            if let Some(token) = value["token"].as_str().filter(|value| valid(value)) {
                let mut response = Json(json!({"signedIn":true})).into_response();
                set_cookie(&mut response, SESSION, token, LOGIN_LIFETIME_SECONDS);
                set_cookie(&mut response, FLOW, "", 0);
                response
            } else {
                let mut response = Json(value).into_response();
                set_cookie(&mut response, FLOW, &flow, 600);
                response
            }
        }
        Err(err) => error(err),
    }
}

async fn legacy_native_login(
    auth: &Auth,
    input: &NativeLogin,
    flow: &str,
    previous: Option<String>,
) -> Result<serde_json::Value, crate::application_error::Error> {
    let bridge = auth.bridge.as_ref().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Authentication provider unavailable.".into(),
    ))?;
    bridge
        .call(
            "nativeAuth",
            json!({"operation":input.operation,"data":input.data,"flow":flow,"previous":previous}),
        )
        .await
}

#[derive(Deserialize)]
pub struct SamlPost {
    #[serde(rename = "SAMLResponse")]
    response: String,
}
pub async fn saml_metadata(State(state): State<AppState>) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match repo.saml_metadata(&state.origin).await {
        Ok(xml) => (
            [
                (header::CONTENT_TYPE, "application/samlmetadata+xml"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            xml,
        )
            .into_response(),
        Err(reason) => error(reason.into()),
    }
}

pub async fn saml_logout(
    State(state): State<AppState>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match repo
        .provider_saml_logout(query.unwrap_or_default(), &state.origin)
        .await
    {
        Ok(destination) => Redirect::to(&destination).into_response(),
        Err(reason) => error(reason.into()),
    }
}
pub async fn saml_logout_response(
    State(state): State<AppState>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match repo
        .finish_saml_logout(query.unwrap_or_default(), &state.origin)
        .await
    {
        Ok(()) => Redirect::to("/login").into_response(),
        Err(reason) => error(reason.into()),
    }
}
pub async fn saml_callback(State(state): State<AppState>, Form(form): Form<SamlPost>) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match repo.accept_saml(form.response, &state.origin).await {
        Ok((id, receipt)) => {
            let mut response = Redirect::to(&format!("/auth/saml/confirm?id={id}")).into_response();
            set_cookie(
                &mut response,
                &format!("__Host-sandstorm-saml-{id}"),
                &receipt,
                300,
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response.headers_mut().insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            response
        }
        Err(reason) => error(reason.into()),
    }
}
#[derive(Deserialize)]
pub struct SamlConfirmation {
    id: String,
}

pub async fn saml_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<SamlConfirmation>,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let bindings: Vec<_> = cookie(&headers, FLOW)
        .map(|c| format!("login:{c}"))
        .into_iter()
        .chain(cookie(&headers, SESSION).map(|c| format!("link:{c}")))
        .collect();
    if !query.id.strip_prefix("_rust_").is_some_and(valid) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let name = format!("__Host-sandstorm-saml-{}", query.id);
    let Some(receipt) = cookie(&headers, &name) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut response = match repo.confirm_saml(&query.id, &receipt, &bindings).await {
        Ok(()) => Redirect::to("/oauth-complete").into_response(),
        Err(reason) => error(reason.into()),
    };
    set_cookie(&mut response, &name, "", 0);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}
async fn saml_login(
    repo: &crate::repository::Repository,
    origin: &str,
    input: &NativeLogin,
    flow: &str,
    previous: Option<String>,
) -> Result<serde_json::Value, crate::application_error::Error> {
    let binding = format!("login:{flow}");
    if input.operation == LoginOperation::SamlStart {
        return Ok(json!(repo.start_saml(&binding, origin).await?));
    }
    let key = input.data["request"]
        .as_str()
        .ok_or((StatusCode::BAD_REQUEST, "Missing SAML request.".into()))?;
    if input.operation == LoginOperation::SamlCancel {
        repo.cancel_saml(&binding, key).await?;
        return Ok(json!({}));
    }
    let Some(identity) = repo.finish_saml(&binding, key).await? else {
        return Ok(json!({"pending":true}));
    };
    let login = repo.login_with_saml(&identity, previous.as_deref()).await?;
    finish_login(repo, login).await
}

async fn native_sign_in(
    auth: &Auth,
    repo: std::sync::Arc<crate::repository::Repository>,
    input: &NativeLogin,
    previous: Option<String>,
) -> Result<serde_json::Value, crate::application_error::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Send {
        email: String,
        standalone: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Login {
        email: String,
        code: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Development {
        name: String,
    }
    let invalid = |_| (StatusCode::BAD_REQUEST, "Invalid sign-in request.".into());
    if input.operation == LoginOperation::SendEmail {
        let data: Send = serde_json::from_value(input.data.clone()).map_err(invalid)?;
        if let Some(id) = &data.standalone {
            if !valid(id) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Invalid standalone sign-in attempt.".into(),
                ));
            }
            repo.standalone_attempt(id).await?;
        }
        let origin = auth.origin.clone();
        // Complete delivery/cleanup even if the browser disconnects mid-request.
        tokio::spawn(async move {
            crate::mail::send_login(&repo, &data.email, &origin, data.standalone.as_deref()).await
        })
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not confirm email delivery. It was not retried.".into(),
            )
        })??;
        return Ok(json!({"sent":true}));
    }
    let login = if input.operation == LoginOperation::Ldap {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct DirectoryLogin {
            username: String,
            password: String,
        }
        let data: DirectoryLogin = serde_json::from_value(input.data.clone()).map_err(invalid)?;
        repo.login_with_ldap(&data.username, &data.password, previous.as_deref())
            .await?
    } else if input.operation == LoginOperation::Dev {
        let data: Development = serde_json::from_value(input.data.clone()).map_err(invalid)?;
        repo.login_with_dev_account(&data.name, auth.allow_dev_accounts, previous.as_deref())
            .await?
    } else {
        let data: Login = serde_json::from_value(input.data.clone()).map_err(invalid)?;
        repo.login_with_email(&data.email, &data.code, previous.as_deref())
            .await?
    };
    finish_login(&repo, login).await
}

async fn finish_login(
    repo: &crate::repository::Repository,
    login: crate::repository::LoginSession,
) -> Result<serde_json::Value, crate::application_error::Error> {
    if login.refresh_quota {
        let result = repo.refresh_directory_quota(&login.token).await;
        if let Err(error) = result {
            repo.revoke(&login.token).await?;
            return Err(error.into());
        }
    }
    Ok(json!({"token":login.token}))
}

async fn native_oauth(
    auth: &Auth,
    repo: &crate::repository::Repository,
    input: &NativeLogin,
    flow: &str,
    previous: Option<String>,
) -> Result<serde_json::Value, crate::application_error::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        provider: String,
        request: Option<String>,
    }
    let data: Input = serde_json::from_value(input.data.clone())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid OAuth request.".into()))?;
    let service = match crate::oauth::Provider::parse(&data.provider) {
        Some(crate::oauth::Provider::Github) => &auth.github,
        Some(crate::oauth::Provider::Google) => &auth.google,
        Some(crate::oauth::Provider::Oidc) => &auth.oidc,
        None => return Err((StatusCode::BAD_REQUEST, "Invalid provider.".into())),
    };
    let binding = format!("login:{flow}");
    if input.operation == LoginOperation::OauthStart {
        return Ok(json!(service.start(repo, &binding).await?));
    }
    let request = data
        .request
        .ok_or((StatusCode::BAD_REQUEST, "Missing OAuth request.".into()))?;
    if input.operation == LoginOperation::OauthCancel {
        service.cancel(&binding, &request);
        return Ok(json!({}));
    }
    match service.finish(repo, &binding, &request).await? {
        crate::oauth::Completion::Pending => Ok(json!({"pending":true})),
        crate::oauth::Completion::Verified(identity) => {
            let login = repo
                .login_with_oauth(&identity, previous.as_deref())
                .await?;
            finish_login(repo, login).await
        }
    }
}
#[derive(Deserialize)]
pub struct OAuthCallback {
    state: String,
    code: Option<String>,
    error: Option<String>,
}
pub async fn oauth_callback(
    State(state): State<AppState>,
    axum::extract::Path(provider): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<OAuthCallback>,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let code = if query.error.is_some() {
        None
    } else {
        query.code.as_deref()
    };
    let service = match crate::oauth::Provider::parse(&provider) {
        Some(crate::oauth::Provider::Github) => &state.auth.github,
        Some(crate::oauth::Provider::Google) => &state.auth.google,
        Some(crate::oauth::Provider::Oidc) => &state.auth.oidc,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    match service.callback(repo, &query.state, code).await {
        Ok(receipt) => {
            let destination = match receipt {
                Some(receipt) => format!(
                    "{}/auth/oauth/confirm/{}?state={}&receipt={}",
                    state.origin, provider, query.state, receipt
                ),
                None => format!("{}/oauth-complete", state.origin),
            };
            private_redirect(&destination)
        }
        Err(_) => (
            StatusCode::GONE,
            "Authorization ended. Close this window and start again.",
        )
            .into_response(),
    }
}

fn private_redirect(location: &str) -> Response {
    let mut response = Redirect::to(location).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

#[derive(Deserialize)]
pub struct OAuthConfirmation {
    state: String,
    receipt: String,
}

pub async fn oauth_confirm(
    State(state): State<AppState>,
    axum::extract::Path(provider): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<OAuthConfirmation>,
    headers: HeaderMap,
) -> Response {
    let service = match crate::oauth::Provider::parse(&provider) {
        Some(crate::oauth::Provider::Github) => &state.auth.github,
        Some(crate::oauth::Provider::Google) => &state.auth.google,
        Some(crate::oauth::Provider::Oidc) => &state.auth.oidc,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let bindings: Vec<_> = cookie(&headers, FLOW)
        .map(|c| format!("login:{c}"))
        .into_iter()
        .chain(cookie(&headers, SESSION).map(|c| format!("link:{c}")))
        .collect();
    if query.state.starts_with("rust_oauth_") {
        let Some(bridge) = &state.auth.bridge else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return match bridge
            .call(
                "oauthConfirm",
                json!({
                    "provider": provider, "state": query.state, "receipt": query.receipt,
                    "bindings": bindings
                }),
            )
            .await
        {
            Ok(_) => private_redirect("/oauth-complete"),
            Err(e) => error(e),
        };
    }
    match service.confirm(&query.state, &query.receipt, &bindings) {
        Ok(()) => private_redirect("/oauth-complete"),
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct LoginDestination {
    standalone: Option<String>,
    setup: Option<String>,
}

fn handoff_destination(headers: &HeaderMap, state: &str) -> Option<String> {
    let value = single_cookie(headers, HANDOFF)?;
    let (nonce, target) = value.split_once('.').unwrap_or((value, ""));
    if nonce != state {
        return None;
    }
    match target {
        "" => Some("/grains".to_owned()),
        "setup" => Some("/setup".to_owned()),
        id if valid(id) => Some(format!("/_sandstorm/standalone/authorize?id={id}")),
        _ => None,
    }
}

pub async fn start(
    State(state): State<AppState>,
    axum::extract::Query(destination): axum::extract::Query<LoginDestination>,
) -> Response {
    if state.origin == state.auth.main_origin {
        return Redirect::to("/login").into_response();
    }
    if state.auth.is_fixture() {
        return Redirect::to("/").into_response();
    }
    let nonce = match secret() {
        Ok(value) => value,
        Err(status) => return status.into_response(),
    };
    let mut response = Redirect::to(&format!(
        "{}/rust-shell-login?state={nonce}",
        state.auth.main_url.trim_end_matches('/')
    ))
    .into_response();
    let value = if destination.setup.as_deref() == Some("1") {
        format!("{nonce}.setup")
    } else if let Some(id) = destination.standalone.filter(|id| valid(id)) {
        format!("{nonce}.{id}")
    } else {
        nonce
    };
    set_cookie(&mut response, HANDOFF, &value, 120);
    response
}

#[derive(Deserialize)]
pub struct Login {
    code: String,
    state: String,
}

pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<Login>,
) -> Response {
    if state.origin == state.auth.main_origin
        || headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            != Some(state.auth.main_origin.as_str())
        || !valid(&form.code)
        || !valid(&form.state)
    {
        return error((
            StatusCode::FORBIDDEN,
            "Invalid sign-in handoff. Start again from the Rust shell.".into(),
        ));
    }
    let Some(destination) = handoff_destination(&headers, &form.state) else {
        return error((
            StatusCode::FORBIDDEN,
            "Invalid sign-in handoff. Start again from the Rust shell.".into(),
        ));
    };
    let previous = cookie(&headers, SESSION);
    let token = if let Some(repo) = &state.auth.repository {
        match repo
            .exchange_login_grant(&form.code, &form.state, previous.as_deref())
            .await
        {
            Ok(token) => token,
            Err(reason) => return error(reason.into()),
        }
    } else if let Some(bridge) = &state.auth.bridge {
        match bridge
            .call(
                "exchange",
                json!({ "code":form.code, "state":form.state, "previous":previous }),
            )
            .await
        {
            Ok(value) => match value["token"].as_str().filter(|s| valid(s)) {
                Some(token) => token.to_owned(),
                None => return StatusCode::BAD_GATEWAY.into_response(),
            },
            Err(reason) => return error(reason),
        }
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.auth.repository.is_some() {
        if let (Some(previous), Some(bridge)) = (previous, state.auth.bridge.clone()) {
            // The old link has already been revoked. Notify the lease owner
            // promptly; its regular sweep also closes leases after an outage.
            tokio::spawn(async move {
                let _ = bridge
                    .call("revokeGrainLeases", json!({"token":previous}))
                    .await;
            });
        }
    }
    let mut response = Redirect::to(&destination).into_response();
    set_cookie(&mut response, SESSION, &token, LOGIN_LIFETIME_SECONDS);
    set_cookie(&mut response, HANDOFF, "", 0);
    response
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(state.origin.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut result = json!({});
    if let Some(session) = session(&state.auth, &headers) {
        match session.logout().await {
            Ok(value) => result = value,
            Err(err) => return error(err),
        }
    }
    if let Some(destination) = result["redirectUrl"].as_str() {
        let valid = reqwest::Url::parse(destination).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        });
        if !valid {
            result = json!({"warning":"Signed out of Sandstorm, but identity-provider logout could not start."});
        }
    }
    let mut response = Json(result).into_response();
    set_cookie(&mut response, SESSION, "", 0);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_reject_ambiguous_or_malformed_credentials() {
        let token = "a".repeat(64);
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            format!("{SESSION}={token}").parse().unwrap(),
        );
        assert_eq!(cookie(&headers, SESSION), Some(token.clone()));
        headers.append(
            header::COOKIE,
            format!("{SESSION}={token}").parse().unwrap(),
        );
        assert_eq!(cookie(&headers, SESSION), None);
        for value in [
            format!("{token}; {SESSION}={token}"),
            "a".repeat(63),
            "A".repeat(64),
            "g".repeat(64),
        ] {
            headers.clear();
            headers.insert(
                header::COOKIE,
                format!("{SESSION}={value}").parse().unwrap(),
            );
            assert_eq!(cookie(&headers, SESSION), None);
        }
    }
}
