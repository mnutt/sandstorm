mod wire;
use crate::{
    auth,
    repository::{
        self,
        push::{Change, Completion, Delivery, Preview, Subscription},
        Repository,
    },
    AppState,
};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode as Code},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use mongodb::bson::{doc, DateTime, Document};
use ring::signature::EcdsaKeyPair;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

static SENDS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);

struct Budget {
    changes: u32,
    tests: u32,
    sends: u32,
    active: Arc<tokio::sync::Semaphore>,
}
struct Limits {
    accounts: HashMap<String, Budget>,
    reset: Instant,
}
static LIMITS: LazyLock<Mutex<Limits>> = LazyLock::new(|| {
    Mutex::new(Limits {
        accounts: HashMap::new(),
        reset: Instant::now(),
    })
});
fn budget<T>(account: &str, apply: impl FnOnce(&mut Budget) -> T) -> T {
    let mut limits = LIMITS.lock().unwrap();
    if Instant::now() >= limits.reset {
        limits.accounts.retain(|_, b| {
            b.changes = 0;
            b.tests = 0;
            b.sends = 0;
            b.active.available_permits() < 4
        });
        limits.reset = Instant::now() + Duration::from_secs(60);
    }
    apply(
        limits
            .accounts
            .entry(account.to_owned())
            .or_insert_with(|| Budget {
                changes: 0,
                tests: 0,
                sends: 0,
                active: Arc::new(tokio::sync::Semaphore::new(4)),
            }),
    )
}
fn take(used: &mut u32, limit: u32) -> bool {
    if *used >= limit {
        return false;
    }
    *used += 1;
    true
}
fn send_permit(account: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
    budget(account, |b| {
        let permit = b.active.clone().try_acquire_owned().ok()?;
        take(&mut b.sends, 24).then_some(permit)
    })
}
fn err(e: repository::Error) -> Code {
    use repository::Error::*;
    match e {
        Unauthorized => Code::UNAUTHORIZED,
        Forbidden | AdminRequired => Code::FORBIDDEN,
        GrantChanged => Code::CONFLICT,
        NotFound => Code::NOT_FOUND,
        Invalid(_) => Code::BAD_REQUEST,
        _ => Code::SERVICE_UNAVAILABLE,
    }
}
fn endpoint(s: &str) -> Result<reqwest::Url, Code> {
    let url = reqwest::Url::parse(s).map_err(|_| Code::BAD_REQUEST)?;
    if s.len() > 4096
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port().is_some()
        || url.as_str() != s
    {
        return Err(Code::BAD_REQUEST);
    }
    Ok(url)
}
async fn keys(repo: &Repository) -> Result<EcdsaKeyPair, Code> {
    wire::key(
        &repo
            .push_key(|| wire::generate().map_err(|_| repository::Error::Unavailable))
            .await
            .map_err(err)?,
    )
    .map_err(|_| Code::INTERNAL_SERVER_ERROR)
}
#[derive(serde::Deserialize)]
pub(crate) struct Request {
    account: String,
    #[serde(default)]
    grain: String,
    #[serde(default)]
    lang: String,
    #[serde(flatten)]
    action: Action,
}
#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum Action {
    Link {
        id: String,
    },
    Status {
        #[serde(flatten)]
        subscription: Subscription,
    },
    Disable {
        revision: String,
    },
    Enable {
        #[serde(flatten)]
        subscription: Subscription,
    },
    Renew {
        revision: String,
        #[serde(flatten)]
        subscription: Subscription,
    },
    Update {
        revision: String,
        enabled: bool,
        scope: String,
        preview: Preview,
    },
    Test,
    TestAll,
}
fn validate_subscription(sub: &Subscription) -> Result<(), Code> {
    endpoint(&sub.endpoint)?;
    let bytes = B64.decode(&sub.p256dh).map_err(|_| Code::BAD_REQUEST)?;
    if bytes.len() != 65
        || p256::PublicKey::from_sec1_bytes(&bytes).is_err()
        || B64.decode(&sub.auth).map_err(|_| Code::BAD_REQUEST)?.len() != 16
    {
        return Err(Code::BAD_REQUEST);
    }
    Ok(())
}
pub(crate) async fn api(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(r): Json<Request>,
) -> Result<Json<Value>, Code> {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&state.origin)
        || state.origin != state.auth.main_origin
    {
        return Err(Code::FORBIDDEN);
    }
    let token = auth::cookie(&headers, auth::SESSION).ok_or(Code::UNAUTHORIZED)?;
    let repo = state
        .auth
        .repository
        .as_deref()
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    if (!r.grain.is_empty() && !repository::valid_id(&r.grain))
        || r.grain.len() > 128
        || r.lang.len() > 48
    {
        return Err(Code::BAD_REQUEST);
    }
    let u = repo.push_user(&token, &r.account).await.map_err(err)?;
    if let Action::Link { id } = &r.action {
        return Ok(Json(
            json!({"path":repo.push_link(&u,&r.grain,id).await.map_err(err)?}),
        ));
    }
    let disabled = repo.push_disabled().await.map_err(err)?;
    if let Action::Status { subscription } = &r.action {
        let mut status = repo
            .push_status(&u, &r.grain, subscription, &r.lang)
            .await
            .map_err(err)?;
        if disabled {
            status["disabled"] = json!(true);
        } else {
            status["publicKey"] = json!(wire::public(&keys(repo).await?));
        }
        return Ok(Json(status));
    }
    if disabled && !matches!(r.action, Action::Disable { .. }) {
        return Err(Code::SERVICE_UNAVAILABLE);
    }
    let test = matches!(r.action, Action::Test | Action::TestAll);
    if !budget(&u.account, |b| {
        if test {
            take(&mut b.tests, 6)
        } else {
            take(&mut b.changes, 12)
        }
    }) {
        return Err(Code::TOO_MANY_REQUESTS);
    }
    let (revision, change) = match &r.action {
        Action::Enable { subscription } => {
            validate_subscription(subscription)?;
            (None, Change::Register(subscription))
        }
        Action::Renew {
            subscription,
            revision,
        } => {
            validate_subscription(subscription)?;
            (Some(revision.as_str()), Change::Renew(subscription))
        }
        Action::Update {
            revision,
            enabled,
            scope,
            preview,
        } => {
            if scope.len() > 134 {
                return Err(Code::BAD_REQUEST);
            }
            (
                Some(revision.as_str()),
                Change::Preferences {
                    grain: &r.grain,
                    enabled: *enabled,
                    scope,
                    preview: *preview,
                },
            )
        }
        Action::Disable { revision } => (Some(revision.as_str()), Change::Disable),
        Action::Test | Action::TestAll => {
            let key = keys(repo).await?;
            let devices = repo
                .push_devices(&u, matches!(r.action, Action::TestAll))
                .await
                .map_err(err)?;
            let mut accepted = 0;
            let mut total = 0;
            for batch in devices.chunks(4) {
                let results = futures::future::join_all(
                    batch
                        .iter()
                        .map(|d| send(repo, &state.origin, &key, d, None)),
                )
                .await;
                for result in results {
                    if !matches!(result, Outcome::Gone) {
                        total += 1;
                    }
                    if matches!(result, Outcome::Sent) {
                        accepted += 1;
                    }
                }
            }
            return Ok(Json(json!({"accepted":accepted,"total":total})));
        }
        Action::Link { .. } | Action::Status { .. } => unreachable!(),
    };
    repo.push_change(&u, revision, change, &r.lang)
        .await
        .map_err(err)?;
    Ok(Json(json!({})))
}
fn field<'a>(row: &'a Document, name: &str) -> &'a str {
    row.get_str(name).unwrap_or("")
}
fn payload(origin: &str, lang: &str, event: Option<(&str, &Delivery)>) -> Value {
    static MESSAGES: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("push.json")).unwrap());
    let msg = repository::languages(lang)
        .find_map(|tag| {
            MESSAGES
                .as_object()?
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(tag))
                .map(|(_, m)| m)
        })
        .unwrap_or(&MESSAGES["en"]);
    let mut data = json!({"web_push":8030,"notification":{"title":"Sandstorm","body":msg["test"],"tag":"sandstorm-test","navigate":format!("{origin}/account"),"icon":format!("{origin}/pwa-192.png")}});
    if let Some((id, d)) = event {
        if let Some(badge) = d.badge {
            data["app_badge"] = json!(badge);
        }
        let n = &mut data["notification"];
        n["tag"] = json!(format!("activity-{id}"));
        let base = if d.grain.is_empty() {
            origin.to_owned()
        } else {
            n.as_object_mut().unwrap().remove("icon");
            format!("{origin}/grain/{}/.sandstorm", d.grain)
        };
        n["navigate"] = json!(format!("{base}/notification/{id}"));
        n["title"] = msg["activity"]["title"].clone();
        n["body"] = msg["activity"]["body"].clone();
        if !d.private {
            if !d.title.is_empty() {
                n["title"] = json!(d.title);
            }
            if !d.body.is_empty() {
                n["body"] = json!(d.body);
            }
            if n.to_string().len() > 3900 {
                n["body"] = msg["activity"]["body"].clone();
            }
        }
    }
    data
}
enum Outcome {
    Sent,
    Gone,
    Rejected,
    Retry(i64),
}
async fn send(
    repo: &Repository,
    origin: &str,
    key: &EcdsaKeyPair,
    device: &Document,
    event: Option<(&Document, &Delivery)>,
) -> Outcome {
    let session = field(device, "_id");
    let binding = field(device, "binding");
    let Ok(_permit) = SENDS.try_acquire() else {
        return Outcome::Retry(5);
    };
    if repo.push_disabled().await.unwrap_or(true) {
        return Outcome::Rejected;
    }
    let d = match repo.live_device(session, binding).await {
        Ok(Some(d)) => d,
        Ok(None) => return Outcome::Gone,
        Err(_) => return Outcome::Retry(5),
    };
    if field(device, "revision") != field(&d, "revision") {
        return Outcome::Retry(2);
    }
    let Some(_account_permit) = send_permit(field(&d, "userId")) else {
        return Outcome::Retry(60);
    };
    let Ok(url) = endpoint(field(&d, "endpoint")) else {
        return Outcome::Rejected;
    };
    let payload = payload(
        origin,
        field(&d, "lang"),
        event.map(|(j, d)| (field(j, "notification"), d)),
    );
    let Ok(body) = wire::encrypt(
        &B64.decode(field(&d, "p256dh")).unwrap_or_default(),
        &B64.decode(field(&d, "auth")).unwrap_or_default(),
        payload.to_string().as_bytes(),
    ) else {
        return Outcome::Rejected;
    };
    let Ok(auth) = wire::authorization(key, &url.origin().ascii_serialization(), origin) else {
        return Outcome::Rejected;
    };
    let request = async {
        let client = crate::outbound_http::push_client(repo, &url).await.ok()?;
        let mut req = client
            .post(url)
            .header("authorization", auth)
            .header("content-encoding", "aes128gcm")
            .header("content-type", "application/octet-stream");
        let mut ttl = 60;
        if let Some((j, _)) = event {
            let topic = B64.encode(Sha256::digest(field(j, "notification")));
            req = req.header("topic", &topic[..32]);
            ttl = (j.get_datetime("expires").ok()?.timestamp_millis()
                - DateTime::now().timestamp_millis())
            .max(0)
                / 1000;
        }
        req.header("ttl", ttl.to_string())
            .body(body)
            .send()
            .await
            .ok()
    };
    let Ok(Some(response)) = tokio::time::timeout(Duration::from_secs(10), request).await else {
        return Outcome::Retry(5);
    };
    match response.status().as_u16() {
        200..=299 => Outcome::Sent,
        404 | 410 => {
            let _ = repo.expire_push(session, binding).await;
            Outcome::Gone
        }
        408 | 429 | 500..=599 => Outcome::Retry(
            response
                .headers()
                .get("retry-after")
                .and_then(|s| s.to_str().ok())
                .and_then(retry_after)
                .unwrap_or(5)
                .clamp(1, 900),
        ),
        _ => Outcome::Rejected,
    }
}
fn retry_after(header: &str) -> Option<i64> {
    header.parse().ok().or_else(|| {
        httpdate::parse_http_date(header)
            .ok()?
            .duration_since(std::time::SystemTime::now())
            .ok()
            .map(|delay| delay.as_secs() as i64 + 1)
    })
}
async fn process(repo: &Repository, origin: &str, j: Document) -> Result<(), repository::Error> {
    let attempts = j.get_i32("attempts").unwrap_or(1);
    let Some(d) = repo.push_delivery(&j).await? else {
        return repo
            .finish_push(
                &j,
                if attempts == 1 {
                    Completion::ReleaseFallback
                } else {
                    Completion::Done
                },
            )
            .await;
    };
    let key = keys(repo)
        .await
        .map_err(|_| repository::Error::Unavailable)?;
    let result = send(repo, origin, &key, &d.device, Some((&j, &d))).await;
    let completion = match result {
        Outcome::Retry(secs) if attempts < 6 => {
            let base = 5000_i64 << (attempts - 1);
            let jitter = i64::from(getrandom::u32().unwrap_or_default()) % base;
            Completion::Retry((secs * 1000).max(base + jitter))
        }
        Outcome::Gone if attempts == 1 => Completion::ReleaseFallback,
        _ => Completion::Done,
    };
    repo.finish_push(&j, completion).await
}
pub async fn worker(repo: Arc<Repository>, origin: String) {
    let mut cleanup = tokio::time::interval(Duration::from_secs(3600));
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = cleanup.tick() => {
                if repo.prune_push().await.is_err() {
                    eprintln!("Could not prune notification previews");
                }
            }
            _ = tick.tick() => {
                let mut batch = vec![];
                for _ in 0..4 {
                    match repo.claim_push().await {
                        Ok(Some(j)) => batch.push(process(&repo, &origin, j)),
                        Ok(None) => break,
                        Err(_) => {
                            eprintln!("Could not claim push job");
                            break;
                        }
                    }
                }
                for result in futures::future::join_all(batch).await {
                    if result.is_err() { eprintln!("Could not process push job"); }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_and_limits() {
        let status: Request = serde_json::from_value(
            json!({"account":"test","action":"status","endpoint":"e","auth":"a"}),
        )
        .unwrap();
        assert!(matches!(status.action,Action::Status{subscription} if subscription.auth=="a"));
        assert!(
            serde_json::from_value::<Request>(json!({"account":"test","action":"renew"})).is_err()
        );
        let permits: Vec<_> = (0..4).map(|_| send_permit("test").unwrap()).collect();
        assert!(send_permit("test").is_none());
        drop(permits);
        assert!(send_permit("test").is_some());
        assert_eq!(retry_after("23"), Some(23));
        let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(120));
        assert!(matches!(retry_after(&date), Some(119..=121)));
    }
    #[test]
    fn private_pin_hides_text_and_targets_only_the_scoped_inbox() {
        let origin = "https://shell.example";
        let mut event = Delivery {
            device: doc! {},
            title: "Alice edited".into(),
            body: "Private note".into(),
            grain: "pad".into(),
            badge: Some(2),
            private: true,
        };
        let msg = payload(origin, "fr-CA", Some(("abc", &event)));
        assert_eq!(msg["app_badge"], 2);
        assert!(msg["notification"].get("icon").is_none());
        assert_eq!(
            msg["notification"]["navigate"],
            "https://shell.example/grain/pad/.sandstorm/notification/abc"
        );
        assert_eq!(
            msg["notification"]["title"],
            payload(origin, "fr", Some(("abc", &event)))["notification"]["title"]
        );
        assert!(!msg.to_string().contains("Alice") && !msg.to_string().contains("Private note"));
        event.private = false;
        event.grain.clear();
        event.badge = None;
        let msg = payload(origin, "en", Some(("abc", &event)));
        assert!(msg.get("app_badge").is_none());
        assert_eq!(msg["notification"]["body"], "Private note");
        assert_eq!(
            msg["notification"]["navigate"],
            "https://shell.example/notification/abc"
        );
    }

    #[test]
    fn only_canonical_https_subscriptions() {
        for url in [
            "http://push.example/a",
            "https://user@push.example/",
            "https://push.example:8443/a",
            "https://push.example/a#fragment",
        ] {
            assert!(endpoint(url).is_err());
        }
        assert!(endpoint("https://push.example/abc").is_ok());
    }
}
