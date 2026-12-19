//! Native system log, connectivity diagnostics, and usage reporting administration.
use crate::{
    auth,
    repository::{Error, Repository},
    shell_capnp::admin_monitoring as api,
    workflow::failure,
    AppState,
};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Form, Router,
};
use futures::{StreamExt, TryStreamExt};
use mongodb::bson::Document;
use std::{path::Path as FsPath, rc::Rc, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, SeekFrom},
};
use tokio_util::io::ReaderStream;

pub(crate) struct Service(pub crate::session::Session);
#[derive(Default)]
pub(crate) struct Counts {
    pub users: f64,
    pub grains: f64,
}
pub(crate) struct Usage {
    pub recent: Counts,
    pub today: Counts,
    pub stats_token: String,
    pub reporting: api::Reporting,
}
pub(crate) struct Sample {
    pub id: String,
    pub timestamp: String,
    pub periods: [Counts; 4],
}
pub(crate) struct AppRow {
    pub id: String,
    pub title: String,
    pub periods: [[f64; 3]; 4],
}
impl Counts {
    fn write(self, mut out: api::counts::Builder<'_>) {
        out.set_users(self.users);
        out.set_grains(self.grains);
    }
}
impl Service {
    fn repo(&self) -> capnp::Result<&Repository> {
        self.0
            .repository
            .as_deref()
            .ok_or_else(|| capnp::Error::failed("Monitoring storage unavailable.".into()))
    }
}
impl api::Server for Service {
    async fn list_scheduled_tasks(
        self: Rc<Self>,
        params: api::ListScheduledTasksParams,
        mut results: api::ListScheduledTasksResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after()?.to_str()?;
        let page = self
            .repo()?
            .admin_scheduled_tasks(&self.0.token, after)
            .await;
        crate::resources::write_task_page(page, results.get().init_result())
    }

    async fn status(
        self: Rc<Self>,
        _: api::StatusParams,
        mut results: api::StatusResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self.repo()?.monitor_status(&self.0.token).await {
            Ok((active, url)) => {
                let mut value = out.init_value();
                value.set_wildcard_url(url);
                active.write(value.init_active());
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn usage(
        self: Rc<Self>,
        _: api::UsageParams,
        mut results: api::UsageResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self.repo()?.monitor_usage(&self.0.token).await {
            Ok(data) => {
                let mut v = out.init_value();
                v.set_reporting(data.reporting);
                v.set_stats_token(data.stats_token);
                data.today.write(v.reborrow().init_today());
                data.recent.write(v.init_recent());
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn history(
        self: Rc<Self>,
        params: api::HistoryParams,
        mut results: api::HistoryResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self
            .repo()?
            .monitor_history(&self.0.token, params.get()?.get_before_id()?.to_str()?)
            .await
        {
            Ok((rows, more)) => {
                let mut v = out.init_value();
                v.set_has_more(more);
                let mut samples = v.init_samples(rows.len() as u32);
                for (i, row) in rows.into_iter().enumerate() {
                    let mut item = samples.reborrow().get(i as u32);
                    item.set_id(row.id);
                    item.set_timestamp(row.timestamp);
                    let mut periods = item.init_periods(4);
                    for (j, count) in row.periods.into_iter().enumerate() {
                        count.write(periods.reborrow().get(j as u32));
                    }
                }
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn apps(
        self: Rc<Self>,
        params: api::AppsParams,
        mut results: api::AppsResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self
            .repo()?
            .monitor_apps(&self.0.token, params.get()?.get_sample_id()?.to_str()?)
            .await
        {
            Ok(rows) => {
                let mut apps = out.init_value().init_rows(rows.len() as u32);
                for (i, row) in rows.into_iter().enumerate() {
                    let mut item = apps.reborrow().get(i as u32);
                    item.set_id(row.id);
                    item.set_title(row.title);
                    let mut periods = item.init_periods(4);
                    for (j, [owners, shared, grains]) in row.periods.into_iter().enumerate() {
                        let mut period = periods.reborrow().get(j as u32);
                        period.set_owners(owners);
                        period.set_shared_users(shared);
                        period.set_grains(grains);
                    }
                }
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn set_reporting(
        self: Rc<Self>,
        params: api::SetReportingParams,
        mut results: api::SetReportingResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self
            .repo()?
            .monitor_reporting(&self.0.token, params.get()?.get_enabled())
            .await
        {
            Ok(()) => {
                out.init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn rotate_stats_token(
        self: Rc<Self>,
        _: api::RotateStatsTokenParams,
        mut results: api::RotateStatsTokenResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_result();
        match self.repo()?.monitor_rotate(&self.0.token).await {
            Ok(()) => {
                out.init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
}

pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    if state.auth.repository.is_none() {
        return Router::new();
    }
    Router::new()
        .route("/admin/status/log/{mode}", post(log))
        .route("/fetchStats/{token}", get(export))
}

const WINDOW: u64 = 8192;
async fn read_end(file: &mut File, size: u64, max: u64) -> std::io::Result<Vec<u8>> {
    let amount = size.min(max);
    file.seek(SeekFrom::Start(size - amount)).await?;
    let mut bytes = Vec::with_capacity(amount as usize);
    file.take(amount).read_to_end(&mut bytes).await?;
    Ok(bytes)
}
async fn tail(dir: &FsPath) -> std::io::Result<Vec<u8>> {
    let mut current = File::open(dir.join("sandstorm.log")).await?;
    let size = current.metadata().await?.len();
    let mut bytes = Vec::new();
    if size < WINDOW {
        match File::open(dir.join("sandstorm.log.1")).await {
            Ok(mut old) => {
                let len = old.metadata().await?.len();
                bytes = read_end(&mut old, len, WINDOW - size).await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    bytes.extend(read_end(&mut current, size, WINDOW).await?);
    Ok(bytes)
}
#[derive(serde::Deserialize, Default)]
struct LogRequest {
    #[serde(default)]
    setup_token: String,
}

async fn valid_host_token(path: &FsPath, token: &str) -> bool {
    if token.len() != 40
        || !token
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return false;
    }
    let Ok(file) = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
    else {
        return false;
    };
    let Ok(meta) = file.metadata().await else {
        return false;
    };
    if !meta.is_file()
        || meta.len() != 40
        || !meta
            .modified()
            .ok()
            .and_then(|v| v.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(15 * 60))
    {
        return false;
    }
    let mut actual = String::new();
    file.take(41).read_to_string(&mut actual).await.is_ok()
        && crate::repository::token_hash(&actual) == crate::repository::token_hash(token)
}

fn same_origin_log_request(origin: &str, headers: &HeaderMap) -> bool {
    // Chromium suppresses Origin on form navigations under the shell's no-referrer policy.
    // Fetch Metadata is browser-controlled and distinguishes same-origin from same-site.
    match headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        Some("null") => headers
            .get("sec-fetch-site")
            .is_some_and(|value| value == "same-origin"),
        Some(value) => value == origin,
        None => false,
    }
}

async fn log_access(
    state: &AppState,
    headers: &HeaderMap,
    input: &LogRequest,
) -> Result<(), Error> {
    let repo = state.auth.repository.as_ref().ok_or(Error::Unavailable)?;
    if !same_origin_log_request(&state.origin, headers) {
        return Err(Error::Forbidden);
    }
    if let Some(token) = auth::cookie(headers, auth::SESSION) {
        match repo.monitor_admin(&token).await {
            Ok(()) => return Ok(()),
            Err(Error::Unauthorized | Error::AdminRequired) => {}
            Err(e) => return Err(e),
        }
    }
    // Bootstrap credentials only have meaning at the primary shell origin.
    if state.origin != state.auth.main_origin {
        return Err(Error::AdminRequired);
    }
    for token in [
        Some(input.setup_token.clone()),
        auth::cookie(headers, "__Host-sandstorm-setup"),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty() && s.len() <= 256)
    {
        match repo.check_setup(&token).await {
            Ok(()) => return Ok(()),
            Err(Error::Unauthorized) => {}
            Err(e) => return Err(e),
        }
    }
    if valid_host_token(FsPath::new("/var/sandstorm/adminToken"), &input.setup_token).await {
        return Ok(());
    }
    Err(Error::AdminRequired)
}

async fn log(
    State(state): State<AppState>,
    Path(mode): Path<String>,
    headers: HeaderMap,
    Form(input): Form<LogRequest>,
) -> Response {
    if let Err(e) = log_access(&state, &headers, &input).await {
        return auth::error(e.into());
    }
    let dir = FsPath::new("/var/log");
    let mut response = match mode.as_str() {
        "tail" => match tail(dir).await {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned().into_response(),
            Err(_) => {
                return (StatusCode::SERVICE_UNAVAILABLE, "Server log unavailable.").into_response()
            }
        },
        "download" => {
            let Ok(file) = File::open(dir.join("sandstorm.log")).await else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            let Ok(meta) = file.metadata().await else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            (
                [
                    (
                        header::CONTENT_DISPOSITION,
                        "attachment; filename=\"sandstorm.log\"",
                    ),
                    (header::CONTENT_TYPE, "application/octet-stream"),
                    (header::CONTENT_LENGTH, &meta.len().to_string()),
                ],
                Body::from_stream(ReaderStream::new(file.take(meta.len()))),
            )
                .into_response()
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

// The bearer URL is compatible with the legacy JSON export, including ISO timestamps.
fn export_row(mut row: Document) -> Result<String, std::io::Error> {
    if let Ok(ts) = row.get_datetime("timestamp") {
        let iso = ts.try_to_rfc3339_string().map_err(std::io::Error::other)?;
        row.insert("timestamp", iso);
    }
    serde_json::to_string(&row).map_err(std::io::Error::other)
}
async fn export(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let Some(repo) = state.auth.repository.as_ref() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let rows = match repo.monitor_export(&token).await {
        Ok(c) => c,
        Err(e) => return auth::error(e.into()),
    };
    let mut first = true;
    let rows = rows.map_err(std::io::Error::other).and_then(move |row| {
        let prefix = if first {
            first = false;
            ""
        } else {
            ","
        };
        std::future::ready(export_row(row).map(|s| format!("{prefix}{s}")))
    });
    let stream = futures::stream::once(async { Ok("[".to_owned()) })
        .chain(rows)
        .chain(futures::stream::once(async { Ok("]".to_owned()) }));
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

const DAY_MS: i64 = 86_400_000;
fn until_sample(now: i64) -> Duration {
    let elapsed = (now - 10 * 3_600_000).rem_euclid(DAY_MS);
    Duration::from_millis((DAY_MS - elapsed) as u64)
}

pub(crate) async fn run(repo: std::sync::Arc<Repository>) {
    loop {
        match repo.ensure_stats_token().await {
            Ok(()) => break,
            Err(e) => {
                eprintln!("Could not initialize statistics link: {e}");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
    loop {
        tokio::time::sleep(until_sample(
            mongodb::bson::DateTime::now().timestamp_millis(),
        ))
        .await;
        let now = mongodb::bson::DateTime::now();
        // Retry transient storage failures within this sampling run. A previously committed
        // record has a deterministic ID, so ambiguous acknowledgements cannot double-send.
        let mut outcome = repo.record_stats(now).await;
        if outcome.is_err() {
            tokio::time::sleep(Duration::from_secs(60)).await;
            outcome = repo.record_stats(now).await;
        }
        match outcome {
            Ok(Some(record)) => {
                if let Err(e) = send_report(&repo, record).await {
                    eprintln!("Could not deliver usage report: {e}");
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("Could not record usage statistics: {e}"),
        }
    }
}
async fn send_report(repo: &Repository, record: Document) -> Result<(), String> {
    let url = reqwest::Url::parse("https://alpha-api.sandstorm.io/data").unwrap();
    let client = crate::outbound_http::server_client(repo, &url).await?;
    let body = export_row(record).map_err(|_| "Invalid usage sample.")?;
    if !repo
        .reporting_enabled()
        .await
        .map_err(|_| "Reporting preference unavailable.")?
    {
        return Ok(());
    }
    // The legacy collector's public ingestion credential is shared by all installations.
    let response = client
        .post(url)
        .bearer_auth("aT-mGyNwsgwZBbZvd5FWr0Ma79O9IehI4NiEO94y_oR")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| "Collector unavailable.")?;
    if !response.status().is_success() {
        return Err(format!("Collector returned HTTP {}.", response.status()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_origin_form_download_under_no_referrer() {
        let mut headers = HeaderMap::new();
        let origin = "https://shell.test";
        assert!(!same_origin_log_request(origin, &headers));
        headers.insert(header::ORIGIN, "null".parse().unwrap());
        for site in ["cross-site", "same-site", "none"] {
            headers.insert("sec-fetch-site", site.parse().unwrap());
            assert!(!same_origin_log_request(origin, &headers));
        }
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(same_origin_log_request(origin, &headers));
        headers.insert(header::ORIGIN, "https://other.test".parse().unwrap());
        assert!(!same_origin_log_request(origin, &headers));
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        assert!(same_origin_log_request(origin, &headers));
    }
    #[test]
    fn sample_at_ten_utc() {
        assert_eq!(until_sample(0), Duration::from_secs(10 * 3600));
        assert_eq!(until_sample(10 * 3_600_000), Duration::from_secs(24 * 3600));
        assert_eq!(until_sample(10 * 3_600_000 - 1), Duration::from_millis(1));
    }
    #[test]
    fn export_preserves_legacy_json_types() {
        let row = mongodb::bson::doc! {
            "_id":"sample",
            "daily":{"activeUsers":2i64, "apps":{"example":{"grains":3}}},
            "timestamp":mongodb::bson::DateTime::from_millis(123)
        };
        let json: serde_json::Value = serde_json::from_str(&export_row(row).unwrap()).unwrap();
        assert_eq!(json["_id"], "sample");
        assert_eq!(json["timestamp"], "1970-01-01T00:00:00.123Z");
        assert_eq!(json["daily"]["activeUsers"], 2);
        assert_eq!(json["daily"]["apps"]["example"]["grains"], 3);
    }

    #[tokio::test]
    async fn tail_across_rotation_and_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("sandstorm.log");
        tokio::fs::write(&current, b"first").await.unwrap();
        assert_eq!(tail(dir.path()).await.unwrap(), b"first");
        tokio::fs::write(dir.path().join("sandstorm.log.1"), vec![b'x'; 9000])
            .await
            .unwrap();
        let bytes = tail(dir.path()).await.unwrap();
        assert_eq!(bytes.len(), 8192);
        assert!(bytes.ends_with(b"first"));
        tokio::fs::write(&current, vec![b'y'; 10000]).await.unwrap();
        assert_eq!(tail(dir.path()).await.unwrap(), vec![b'y'; 8192]);
    }
    #[tokio::test]
    async fn host_token_is_expiring_and_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("adminToken");
        let token = "a".repeat(40);
        std::fs::write(&path, &token).unwrap();
        assert!(valid_host_token(&path, &token).await);
        assert!(!valid_host_token(&path, &"b".repeat(40)).await);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(15 * 60 + 1))
            .unwrap();
        assert!(!valid_host_token(&path, &token).await);
    }
}
