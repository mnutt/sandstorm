mod account_purge;
mod acme;
mod admin_appsnet;
mod admin_certs;
mod admin_config;
mod admin_identity;
mod admin_monitor;
mod app_router;
mod app_services;
mod application_error;
mod auth;
mod backup;
mod bridge;
mod cleanup;
mod dev;
mod file_jobs;
mod grain;
mod grain_log;
mod image;
mod inbound_mail;
mod interop;
mod mail;
mod notification;
mod outbound_http;
mod package_install;
mod picture;
mod powerbox;
mod profile;
mod push;
mod readiness;
mod resources;
mod restore;
mod sandcats;
mod scheduler;
mod service;
mod session;
mod setup;
mod shared;
mod sharing;
mod shell_services;
mod standalone;
mod static_host;
mod storage_usage;
mod template;
mod tls;
mod transfers;
mod transport;
mod workflow;

// The cross-layer tests use private fixtures from both sides of the RPC boundary.
#[cfg(test)]
#[path = "../../repository/src/repository/mod.rs"]
mod repository;
#[cfg(test)]
#[path = "../../repository/src/storage/mod.rs"]
mod storage;
#[cfg(not(test))]
use sandstorm_repository::{repository, storage};
#[cfg(test)]
use storage::{github, google, oidc};
use storage::{mongo_bootstrap, oauth};

use sandstorm_backend as backend;
use sandstorm_backend_schema::sandstorm_capnp;
use sandstorm_model::{domain, read_model};
use sandstorm_rpc::{list_delta, observation, rpc_protocol};
use sandstorm_schema::{fixture_capnp, shell_capnp};

use axum::{
    extract::{ws::WebSocketUpgrade, DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use std::{net::SocketAddr, path::PathBuf};
use tokio::sync::mpsc;
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

type Connection = (
    axum::extract::ws::WebSocket,
    Option<crate::session::Session>,
    Option<SharedConnection>,
);

struct SharedConnection {
    backend: Option<backend::Backend>,
    repo: std::sync::Arc<repository::Repository>,
    origin: String,
    standalone: Option<crate::shared::StandaloneBinding>,
}

enum Listener {
    Tcp(tokio::net::TcpListener),
    Unix(tokio::net::UnixListener),
}

fn proxy_host(origin: &str) -> Result<String, Box<dyn std::error::Error>> {
    let uri: Uri = origin.parse()?;
    let authority = uri.authority().ok_or("RUST_SHELL_ORIGIN needs a host")?;
    let host = authority.host();
    let local_http = uri.scheme_str() == Some("http")
        && (matches!(host, "localhost" | "127.0.0.1") || host.ends_with(".localhost"));
    if !(uri.scheme_str() == Some("https") || local_http)
        || authority.as_str().contains('@')
        || uri.path_and_query().is_some_and(|p| p.as_str() != "/")
        || origin.ends_with('/')
    {
        return Err(
            "RUST_SHELL_ORIGIN must be an HTTPS or local HTTP origin without a path".into(),
        );
    }
    Ok(authority.to_string())
}

async fn shutdown() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
}

#[derive(Clone)]
struct AppState {
    backup_dir: Option<PathBuf>,
    auth: auth::Auth,
    origin: String,
    host: String,
    ui_build: Option<String>,
    sockets: mpsc::Sender<Connection>,
    package_uploads: mpsc::Sender<package_install::Upload>,
}

async fn upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Host is checked as well as Origin to reject loopback DNS rebinding.
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(&state.host)
        || headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&state.origin)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let fixture = state.auth.is_fixture();
    let session = auth::session(&state.auth, &headers);
    let account = match &session {
        Some(session) => match session.info().await {
            Ok(info) => Some(info.account),
            Err((StatusCode::UNAUTHORIZED, _)) => None,
            Err(error) => return auth::error(error),
        },
        None => None,
    };
    let admitted = fixture || account.is_some();
    let mut hello = serde_json::json!({
        "fixture": fixture,
        "account": account,
        "build": state.ui_build,
    });
    let public = (!admitted).then(|| {
        let mut settings = state
            .auth
            .repository
            .as_ref()
            .map(|repo| repo.public_configuration())
            .unwrap_or_else(|| tokio::sync::watch::channel(serde_json::json!({})).1);
        hello["configuration"] = settings.borrow_and_update().clone();
        settings
    });
    // Signed-out clients only need WebSocket control frames.
    let limit = if admitted {
        transport::MAX_MESSAGE
    } else {
        125
    };
    ws.max_message_size(limit)
        .max_frame_size(limit)
        .on_upgrade(move |mut socket| async move {
            use axum::extract::ws::Message;
            if socket.send(Message::Text(hello.to_string().into())).await.is_err() {
                return;
            }
            // Browsers can't read a rejected upgrade's HTTP status. Report sign-out
            // explicitly, but never hand an unauthenticated socket to RPC.
            if let Some(mut settings) = public {
                loop {
                    tokio::select! {
                        message = socket.recv() => match message {
                            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                            _ => break,
                        },
                        Ok(()) = settings.changed() => {
                            let update = serde_json::json!({"configuration": &*settings.borrow_and_update()});
                            if socket.send(Message::Text(update.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
            let _ = state.sockets.send((socket, session, None)).await;
        })
}

async fn upgrade_shared(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(&state.host)
        || headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&state.origin)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(repo) = state.auth.repository.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let account = auth::session(&state.auth, &headers);
    ws.max_message_size(transport::MAX_MESSAGE)
        .max_frame_size(transport::MAX_MESSAGE)
        .on_upgrade(move |socket| async move {
            let _ = state
                .sockets
                .send((
                    socket,
                    account,
                    Some(SharedConnection {
                        backend: state.auth.backend,
                        repo,
                        origin: state.origin,
                        standalone: None,
                    }),
                ))
                .await;
        })
}

const VIEWER_ASSETS: &str = "/_sandstorm/viewer/assets";

fn viewer_assets(assets: &std::path::Path) -> Router {
    let files = ServeDir::new(assets.join(&VIEWER_ASSETS[1..]))
        .precompressed_br()
        .precompressed_gzip();
    Router::new()
        .fallback_service(files)
        .layer(axum::middleware::map_response(
            |uri: Uri, mut response: Response| async move {
                // Vite names bundles <name>-<eight-character hash>.<extension>.
                let fingerprinted = uri.path().rsplit_once('.').is_some_and(|(stem, ext)| {
                    matches!(ext, "js" | "css" | "svg")
                        && stem.as_bytes().last_chunk::<9>().is_some_and(|suffix| {
                            suffix[0] == b'-'
                                && suffix[1..]
                                    .iter()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                        })
                });
                if fingerprinted
                    && (response.status().is_success()
                        || response.status() == StatusCode::NOT_MODIFIED)
                {
                    response.headers_mut().insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("public, max-age=31536000, immutable"),
                    );
                    response
                        .headers_mut()
                        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
                }
                response
            },
        ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    if let Some(command) = args.next() {
        let port = args
            .next()
            .ok_or("Mongo port is required")?
            .parse::<std::num::NonZeroU16>()?;
        if command == "--dev-package" {
            return repository::dev_packages::run(port.get(), args).await;
        }
        if command != "--initialize-mongo" {
            return Err("Unknown Rust shell command".into());
        }
        if args.next().is_some() {
            return Err("Unexpected Mongo initialization argument".into());
        }
        return Ok(mongo_bootstrap::run(port.get()).await?);
    }
    let assets = std::env::var_os("RUST_SHELL_ASSETS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../frontend/dist"));
    if !assets.join("index.html").is_file() {
        return Err("frontend missing: run npm ci && npm run build in frontend".into());
    }
    let (listener, host, origin) = if let Some(socket) = std::env::var_os("RUST_SHELL_SOCKET") {
        use std::os::unix::fs::PermissionsExt;
        let origin = std::env::var("RUST_SHELL_ORIGIN")?;
        let host = proxy_host(&origin)?;
        // The supervisor owns stale-socket cleanup. Never unlink another listener here.
        let listener = tokio::net::UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        (Listener::Unix(listener), host, origin)
    } else {
        let addr: SocketAddr = std::env::var("RUST_SHELL_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:6082".into())
            .parse()?;
        if !addr.ip().is_loopback() {
            return Err("the fixture shell must bind to a loopback address".into());
        }
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let host = listener.local_addr()?.to_string();
        let origin = format!("http://{host}");
        (Listener::Tcp(listener), host, origin)
    };
    let fixture_socket = std::env::var_os("RUST_SHELL_FIXTURE_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let (sockets, mut receiver) = mpsc::channel::<Connection>(16);
    let main_url = std::env::var("RUST_SHELL_MAIN_URL")
        .unwrap_or_else(|_| "http://sandstorm.localhost:6080".into());
    let mongo_uri = std::env::var("RUST_SHELL_MONGO_URL");
    let bridge = match std::env::var_os("RUST_SHELL_TEST_BRIDGE").filter(|v| !v.is_empty()) {
        Some(path) if mongo_uri.is_err() => Some(bridge::Bridge::new(PathBuf::from(path))?),
        Some(_) => return Err("Test fixtures cannot use the installed database".into()),
        None => None,
    };
    if (bridge.is_some() || mongo_uri.is_ok()) && matches!(listener, Listener::Tcp(_)) {
        return Err("The authenticated shell requires the gateway Unix socket".into());
    }
    let standalone =
        std::env::var_os("RUST_SHELL_CLI_SOCKET").map(|_| repository::StandaloneSchema {
            testing: std::env::var("RUST_SHELL_IS_TESTING").as_deref() == Ok("true"),
            dev_accounts: std::env::var("RUST_SHELL_ALLOW_DEV_ACCOUNTS").as_deref() == Ok("true"),
        });
    let repository = match mongo_uri {
        Ok(_)
            if standalone.is_none()
                || reqwest::Url::parse(&main_url)?
                    .origin()
                    .ascii_serialization()
                    != origin =>
        {
            return Err("The installed Rust shell must be the primary shell".into());
        }
        Ok(uri) => Some(
            repository::Repository::connect_with_schema(
                &uri,
                &main_url,
                &std::env::var("RUST_SHELL_WILDCARD_HOST")?,
                std::env::var("RUST_SHELL_ALLOW_UNINVITED").as_deref() == Ok("true"),
                standalone,
            )
            .await?,
        ),
        Err(std::env::VarError::NotPresent) if standalone.is_some() => {
            return Err("Standalone mode requires Mongo".into());
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    if let Ok(domain) = std::env::var("RUST_SHELL_SANDCATS_DOMAIN") {
        tokio::spawn(sandcats::run(main_url.clone(), domain));
    }
    let backend = std::env::var_os("RUST_SHELL_BACKEND_SOCKET")
        .map(|path| backend::Backend::new(path.into()));
    let services_listener = if let Some(path) = std::env::var_os("RUST_SHELL_SERVICES_SOCKET") {
        use std::os::unix::fs::PermissionsExt;
        let repo = repository.clone().ok_or("Shell services require Mongo")?;
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        repo.end_previous_native_sessions().await?;
        Some((
            listener,
            repo,
            backend
                .clone()
                .ok_or("owner router requires backend socket")?,
        ))
    } else {
        None
    };
    let cli_listener = if let Some(path) = std::env::var_os("RUST_SHELL_CLI_SOCKET") {
        use std::os::unix::fs::PermissionsExt;
        let repo = repository
            .clone()
            .ok_or("Certificate administration requires Mongo")?;
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o770))?;
        Some((listener, repo))
    } else {
        None
    };
    let smtp_listener = if let Some(path) = std::env::var_os("RUST_SHELL_SMTP_SOCKET") {
        use std::os::unix::fs::PermissionsExt;
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Some((
            listener,
            repository.clone().ok_or("SMTP requires Mongo")?,
            backend.clone().ok_or("SMTP requires backend")?,
            reqwest::Url::parse(&main_url)?
                .host_str()
                .ok_or("Missing SMTP host")?
                .to_owned(),
        ))
    } else {
        None
    };
    let (transfer_requests, transfer_inbox) = mpsc::channel(32);
    let (log_requests, mut log_watches) = mpsc::channel::<grain_log::Watch>(16);
    let (package_uploads, package_requests) = mpsc::channel(package_install::UPLOAD_QUEUE);
    let package_worker = repository.clone().zip(backend.clone());
    let dev_port = std::env::var("RUST_SHELL_DEV_PORT")
        .ok()
        .map(|value| value.parse::<std::num::NonZeroU16>())
        .transpose()?;
    let ui_build = match std::fs::read_to_string(assets.join("shell-build-id.txt")) {
        Ok(id) if dev_port.is_none() => Some(id.trim().to_owned()),
        Ok(_) => None,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let state = AppState {
        ui_build,
        package_uploads,
        backup_dir: std::env::var_os("RUST_SHELL_BACKUP_DIR").map(PathBuf::from),
        auth: auth::Auth {
            github: oauth::Service::new(&main_url, oauth::Provider::Github),
            google: oauth::Service::new(&main_url, oauth::Provider::Google),
            oidc: oauth::Service::new(&main_url, oauth::Provider::Oidc),
            origin: origin.clone(),
            allow_dev_accounts: std::env::var("RUST_SHELL_ALLOW_DEV_ACCOUNTS").as_deref()
                == Ok("true"),
            file_jobs: Default::default(),
            backend,
            repository: repository.clone(),
            bridge,
            main_origin: reqwest::Url::parse(&main_url)?
                .origin()
                .ascii_serialization(),
        },
        origin: origin.clone(),
        host,
        sockets,
    };
    let fixture = state.auth.is_fixture();
    let wildcard = std::env::var("RUST_SHELL_WILDCARD_HOST").unwrap_or_default();
    let main = reqwest::Url::parse(&main_url)?;
    let wildcard_origin = |id: &str| -> Result<String, Box<dyn std::error::Error>> {
        if wildcard.is_empty() {
            return Ok(String::new());
        }
        let url = reqwest::Url::parse(&format!(
            "{}://{}",
            main.scheme(),
            wildcard.replace('*', id)
        ))?;
        Ok(url.origin().ascii_serialization())
    };
    let static_origin = wildcard_origin("static")?;
    let local_sources = if origin.starts_with("http://") && !fixture {
        " http://*.localhost:* http://localhost:* http://127.0.0.1:*"
    } else {
        ""
    };
    let offer_policy = HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src https:{local_sources}; frame-ancestors https:{local_sources}"
    ))?;
    let shell_policy = HeaderValue::from_str(&format!(
        "default-src 'self'; img-src 'self' data: https:{local_sources}; connect-src 'self' {} {}; style-src 'self' 'unsafe-inline'; frame-src https:{local_sources}; frame-ancestors 'none'",
        static_origin,
        wildcard_origin("selftest-monitor")?
    ))?;
    let index = ServeFile::new(assets.join("index.html"));
    let setup_page = ServeFile::new(assets.join("setup.html"));
    let frontend: Router<AppState> = if let Some(port) = dev_port {
        eprintln!("Rust shell frontend development proxy: 127.0.0.1:{port}");
        Router::new()
            .route("/__vite_hmr", get(dev::hmr))
            .fallback(dev::frontend)
            .with_state(dev::Frontend::new(port.get(), origin.clone())?)
    } else {
        Router::new()
            .route_service("/notifications", index.clone())
            .route_service("/notification/{id}", index.clone())
            .route_service("/grain", index.clone())
            .route_service("/grains", index.clone())
            .route_service("/transfers", index.clone())
            .route_service("/trash", index.clone())
            .route_service("/install", index.clone())
            .route_service("/install/{id}", index.clone())
            .route_service("/install/{id}/", index.clone())
            .route_service("/apps", index.clone())
            .route_service("/apps/{id}", index.clone())
            .route_service("/apps/{id}/", index.clone())
            .route_service("/admin", index.clone())
            .route_service("/admin/{section}", index.clone())
            .route_service("/admin/users", index.clone())
            .route_service("/admin/users/{id}", index.clone())
            .route_service("/admin/users/invite", index.clone())
            .route_service("/signup/{key}", index.clone())
            .route_service("/account", index.clone())
            .route_service("/setup", setup_page.clone())
            .route_service("/setup/token/{token}", setup_page)
            .route_service("/login", index.clone())
            .route_service("/oauth-complete", index.clone())
            .route_service("/grainlog/{id}", index.clone())
            .route_service("/grain/{id}", index.clone())
            .route_service("/grain/{id}/", index.clone())
            .route_service("/grain/{id}/{*path}", index.clone())
            .route_service("/shared/{token}", index.clone())
            .route_service("/shared/{token}/", index.clone())
            .route_service("/shared/{token}/{*path}", index)
            .nest_service(VIEWER_ASSETS, viewer_assets(&assets))
            .fallback_service(ServeDir::new(assets.clone()))
    };
    let static_repository = state.auth.repository.clone();
    if let Some(repo) = state
        .auth
        .repository
        .clone()
        .filter(|_| state.origin == state.auth.main_origin)
    {
        tokio::spawn(push::worker(repo, state.origin.clone()));
    }
    let standalone = if state.origin == state.auth.main_origin {
        standalone::viewer(&state, &assets)
    } else {
        None
    };
    let standalone_admin = state.auth.bridge.is_none();
    let resume_expiry = state.auth.repository.clone().filter(|_| standalone_admin);
    let file_jobs = state.auth.file_jobs.clone();
    let file_cleanup = state
        .auth
        .repository
        .clone()
        .zip(state.auth.backend.clone());
    let transfer_dir = state.backup_dir.clone();
    let transfer_repo = state.auth.repository.clone();
    let app = frontend
        .merge(transfers::routes(&state.auth, transfer_requests))
        // Keep the isolated offer-template document out of Vite's HTML transforms.
        .route_service("/offer-template.html", ServeFile::new(assets.join("offer-template.html")))
        .route_service("/offer-template.js", ServeFile::new(assets.join("offer-template.js")))
        .route("/healthz", get(move || async move { if fixture { "rust-shell fixture spike\n" } else { "rust-shell authenticated\n" } }))
        .merge(setup::routes(&state))
        .merge(admin_monitor::routes(&state))
        .merge(grain_log::routes(&state.auth, log_requests))
        .route("/auth/options", get(auth::options))
        .route("/api/push", post(push::api).layer(DefaultBodyLimit::max(16384)))
        .route("/_sandstorm/standalone/authorize", get(standalone::confirm).post(standalone::approve))
        .route("/auth/native", post(auth::native_login))
        // Match the legacy URL-encoded SAML POST limit before decoding XML.
        .route("/auth/saml/metadata", get(auth::saml_metadata))
        .route("/auth/oauth/confirm/{provider}", get(auth::oauth_confirm))
        .route("/auth/saml/confirm", get(auth::saml_confirm))
        .route("/auth/saml/logout/response", get(auth::saml_logout_response))
        .route("/auth/saml/logout", get(auth::saml_logout))
        .route("/auth/saml/callback", post(auth::saml_callback).layer(DefaultBodyLimit::max(100 * 1024)))
        .route("/_oauth/{provider}", get(auth::oauth_callback))
        .route("/auth/logout", post(auth::logout))
        .route("/profile-picture", post(picture::upload))
        .route("/upload-backup/{id}", post(restore::upload))
        .route("/upload-package", post(package_install::upload))
        .route("/profile-picture/{id}", get(image::avatar))
        .route("/image-assets/{id}", get(image::icon))
        .route("/download-backup/{id}", get(backup::download))
        .route("/rpc", get(upgrade))
        .route("/shared-rpc", get(upgrade_shared))
        .layer(axum::middleware::from_fn_with_state(state.clone(), |State(state): State<AppState>, request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| async move {
            let host = request.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
            let callback = matches!(request.uri().path(), "/_oauth/github" | "/_oauth/google" | "/_oauth/oidc") &&
                (format!("https://{host}") == state.auth.main_origin || format!("http://{host}") == state.auth.main_origin);
            if host != state.host && !callback {
                return StatusCode::FORBIDDEN.into_response();
            }
            next.run(request).await
        }))
        .with_state(state)
        .layer(DefaultBodyLimit::max(transport::MAX_MESSAGE))
        .layer(SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, HeaderValue::from_static("no-store")))
        .layer(SetResponseHeaderLayer::overriding(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")))
        .layer(axum::middleware::from_fn_with_state((shell_policy, offer_policy), |State((shell_policy, offer_policy)): State<(HeaderValue, HeaderValue)>, request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| async move {
            let policy = if request.uri().path() == "/offer-template.html" {
                offer_policy
            } else if request.uri().path().starts_with("/image-assets/")
                || request.uri().path().starts_with("/profile-picture/") {
                HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox; frame-ancestors 'none'")
            } else {
                shell_policy
            };
            let mut response = next.run(request).await;
            response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy);
            response
        }))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"),
        ));
    let app = if let Some(viewer) = standalone {
        app.layer(axum::middleware::from_fn_with_state(
            viewer,
            standalone::dispatch,
        ))
    } else {
        app
    };
    let app = if let Some(repo) = static_repository {
        let authority = static_origin
            .parse::<Uri>()?
            .authority()
            .ok_or("Missing static host")?
            .as_str()
            .to_owned();
        app.layer(axum::middleware::from_fn_with_state(
            (std::sync::Arc::<str>::from(authority), repo),
            static_host::dispatch,
        ))
    } else {
        app
    };
    eprintln!(
        "Rust shell: {origin} ({}; Ctrl-C to stop)",
        if fixture {
            "fixture data only"
        } else {
            "authenticated shell"
        }
    );
    // Axum hands Send sockets to this LocalSet; all capability state stays local.
    tokio::task::LocalSet::new()
        .run_until(async move {
            if let Some(repo) = resume_expiry {
                tokio::task::spawn_local(template::expire_unused(repo.clone()));
                tokio::task::spawn_local(auth::expire_resume_tokens(repo));
            }
            tokio::task::spawn_local(transfers::run(transfer_inbox, transfer_dir, transfer_repo));
            tokio::task::spawn_local(package_install::uploads(package_requests));
            let storage_usage = package_worker.clone().map(|(repo, backend)| storage_usage::StorageUsage::new(repo, backend));
            if let Some((repo, backend)) = package_worker {
                tokio::task::spawn_local(scheduler::run(repo.clone(), backend.clone()));
                tokio::task::spawn_local(package_install::maintenance::run(repo.clone()));
                tokio::task::spawn_local(package_install::run(repo, backend));
            }
            if let Some((repo, backend)) = file_cleanup {
                if standalone_admin {
                    tokio::task::spawn_local(admin_monitor::run(repo.clone()));
                    tokio::task::spawn_local(repo.clone().expire_trash());
                    tokio::task::spawn_local(account_purge::run(repo.clone(), backend.clone()));
                }
                tokio::task::spawn_local(cleanup::run(repo, backend, file_jobs));
            }
            let server = async move {
                match listener {
                    Listener::Tcp(listener) => {
                        axum::serve(listener, app)
                            .with_graceful_shutdown(shutdown())
                            .await
                    }
                    Listener::Unix(listener) => {
                        axum::serve(listener, app)
                            .with_graceful_shutdown(shutdown())
                            .await
                    }
                }
            };
            let services_server = async move {
                match services_listener {
                    Some((listener, repo, backend)) => shell_services::serve(listener, repo, backend).await,
                    None => std::future::pending().await,
                }
            };
            let smtp_server = async move {
                match smtp_listener {
                    Some((listener,repo,backend,host)) => inbound_mail::serve(listener,repo,backend,host).await,
                    None => std::future::pending().await,
                }
            };
            let cli_server = async move {
                match cli_listener {
                    Some((listener, repo)) => {
                        tokio::task::spawn_local(acme::schedule(repo.clone()));
                        shell_services::serve_local(listener, move || {
                            let cli: sandstorm_capnp::backend_capnp::shell_cli::Client =
                                capnp_rpc::new_client(acme::Cli(repo.clone()));
                            cli.client
                        }).await
                    },
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(server, services_server, smtp_server, cli_server);
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    result = &mut cli_server => { result?; break; }
                    result = &mut smtp_server => { result?; break; }
                    result = &mut services_server => { result?; break; }
                    result = &mut server => { result?; break; }
                    Some(watch) = log_watches.recv() => { connections.spawn_local(watch.run()); }
                    Some((socket, session, shared_repo)) = receiver.recv() => {
                        let fixture_socket = fixture_socket.clone();
                        let storage_usage = storage_usage.clone();
                        connections.spawn_local(async move {
                            if let Some(shared) = shared_repo { transport::serve_shared(socket,shared,storage_usage,session).await; }
                            else { transport::serve(socket, fixture_socket, session, storage_usage).await; }
                        });
                    }
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
            Ok::<_, std::io::Error>(())
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::proxy_host;

    #[test]
    fn proxy_origin_requires_https_except_on_localhost() {
        assert_eq!(
            proxy_host("http://sandstorm.localhost:6080").unwrap(),
            "sandstorm.localhost:6080"
        );
        assert_eq!(
            proxy_host("https://example.test:7443").unwrap(),
            "example.test:7443"
        );
        assert_eq!(proxy_host("https://[::1]:7443").unwrap(), "[::1]:7443");
        for invalid in [
            "http://example.test",
            "http://notlocalhost",
            "http://localhost.example.test",
            "http://user@localhost",
            "http://localhost/path",
            "https://user@example.test",
            "https://example.test/",
            "https://example.test/path",
            "https://example.test?x=1",
        ] {
            assert!(proxy_host(invalid).is_err(), "{invalid}");
        }
    }
}
