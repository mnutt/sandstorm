//! Temporary, per-account mass transfers. All control and worker state lives on
//! the shell LocalSet. A restart discards authorizations, never replays a restore.
mod download;
mod routes;
use crate::{
    application_error::Error,
    auth,
    repository::{token_hash, Repository},
    session::Session,
};
use axum::{http::StatusCode, response::Response, Json};
pub(crate) use routes::routes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub(crate) const MAX_GRAINS: usize = 10000;
const LIFETIME: Duration = Duration::from_secs(7200);
type Result<T> = std::result::Result<T, Error>;
fn invalid(message: &str) -> Error {
    (StatusCode::BAD_REQUEST, message.into())
}
fn forbidden() -> Error {
    (
        StatusCode::FORBIDDEN,
        "Transfer authorization is missing or expired.".into(),
    )
}
fn unavailable() -> Error {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Transfer unavailable.".into(),
    )
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Grain {
    #[serde(rename = "_id")]
    pub id: String,
    pub title: String,
    pub app_id: String,
    pub app_version: i64,
    pub package_id: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub last_used: i64,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum Action {
    Status,
    Offer { destination: String },
    Accept { source: String, token: String },
    Select { id: Option<String>, selected: bool },
    Start,
    Pause,
    Retry,
    Cancel,
}
enum Operation {
    Control(Box<Session>, String, Action),
    List(String),
    Prepare(String, String),
    Revoke(String),
    Download(String),
}
pub(crate) struct Request(Operation, oneshot::Sender<Response>);

struct Outgoing {
    session: Session,
    destination: String,
    hash: String,
    grains: std::collections::HashSet<String>,
    preparing: bool,
    // One outstanding single-use archive per transfer.
    file: Option<PreparedArchive>,
}

// Keep the native, account-bound backup ID private to the source server.
struct PreparedArchive {
    hash: String,
    backup: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    grain: Grain,
    selected: bool,
    local_id: Option<String>,
    error: Option<String>,
}
struct Incoming {
    source: String,
    token: String,
    items: Vec<Item>,
    running: bool,
    current: Option<usize>,
    stop: tokio_util::sync::CancellationToken,
}
enum Direction {
    Send(Box<Outgoing>),
    Receive(Incoming),
}
struct Transfer {
    expires: Instant,
    direction: Direction,
}
type Entry = Rc<RefCell<Transfer>>;
#[derive(Default)]
struct Registry {
    accounts: RefCell<HashMap<String, Entry>>,
    directory: PathBuf,
}

fn valid_origin(origin: &str) -> bool {
    reqwest::Url::parse(origin).is_ok_and(|url| {
        url.origin().ascii_serialization() == origin && crate::proxy_host(origin).is_ok()
    })
}
pub(crate) async fn run(mut requests: mpsc::Receiver<Request>, directory: Option<PathBuf>) {
    let Some(directory) = directory else { return };
    let registry = Rc::new(Registry {
        directory,
        ..Default::default()
    });
    let mut sweep = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = sweep.tick() => registry.expire(),
            request = requests.recv() => {
                let Some(Request(op, reply)) = request else { break };
                let registry = registry.clone();
                tokio::task::spawn_local(async move {
                    let response = registry.handle(op).await.unwrap_or_else(auth::error);
                    let _ = reply.send(response);
                });
            }
        }
    }
}

impl Registry {
    fn expire(&self) {
        self.accounts.borrow_mut().retain(|_, entry| {
            let state = entry.borrow();
            let active = state.expires > Instant::now();
            if !active {
                if let Direction::Receive(input) = &state.direction {
                    input.stop.cancel();
                }
            }
            active
        });
    }
    fn offer(&self, hash: &str) -> Result<(String, Entry)> {
        self.accounts
            .borrow()
            .iter()
            .find_map(|(id, entry)| {
                let state = entry.borrow();
                if let Direction::Send(out) = &state.direction {
                    if out.hash == hash && state.expires > Instant::now() {
                        return Some((id.clone(), entry.clone()));
                    }
                }
                None
            })
            .ok_or_else(forbidden)
    }
    fn active(&self, id: &str, entry: &Entry) -> bool {
        self.accounts
            .borrow()
            .get(id)
            .is_some_and(|current| Rc::ptr_eq(current, entry))
            && entry.borrow().expires > Instant::now()
    }
    async fn handle(self: Rc<Self>, op: Operation) -> Result<Response> {
        use axum::response::IntoResponse;
        match op {
            Operation::Control(session, account, action) => {
                Ok(Json(self.control(*session, account, action).await?).into_response())
            }
            Operation::Revoke(hash) => {
                if let Ok((id, _)) = self.offer(&hash) {
                    self.accounts.borrow_mut().remove(&id);
                }
                Ok(StatusCode::OK.into_response())
            }
            Operation::Download(file) => {
                let hash = token_hash(&file);
                let (entry, session, backup) = self
                    .accounts
                    .borrow()
                    .values()
                    .find_map(|entry| {
                        let state = entry.borrow();
                        let Direction::Send(out) = &state.direction else {
                            return None;
                        };
                        let file = out.file.as_ref()?;
                        (state.expires > Instant::now() && file.hash == hash)
                            .then(|| (entry.clone(), out.session.clone(), file.backup.clone()))
                    })
                    .ok_or_else(forbidden)?;
                // Mongo atomically claims the archive. Keep the reference through
                // transient failures and never remove a newer preparation.
                let response =
                    crate::backup::download_for_session(&session, &self.directory, &backup).await;
                if response.status().is_success() {
                    if let Direction::Send(out) = &mut entry.borrow_mut().direction {
                        out.file.take_if(|file| file.hash == hash);
                    }
                }
                Ok(response)
            }
            Operation::List(ref hash) | Operation::Prepare(ref hash, _) => {
                let (id, entry) = self.offer(hash)?;
                let session = {
                    let mut state = entry.borrow_mut();
                    let Direction::Send(out) = &mut state.direction else {
                        return Err(forbidden());
                    };
                    if let Operation::Prepare(_, ref grain) = op {
                        if !out.grains.contains(grain) {
                            return Err(forbidden());
                        }
                        if out.preparing {
                            return Err(invalid("Already preparing a backup."));
                        }
                        out.preparing = true;
                    }
                    out.session.clone()
                };
                let repo = session.repository.as_ref().ok_or_else(unavailable)?;
                if let Operation::Prepare(_, grain) = op {
                    let result = async {
                        let file = auth::secret().map_err(|_| unavailable())?;
                        repo.transfer_account(&session.token, false).await?;
                        let backup = session.prepare_backup(&grain).await?;
                        if !self.active(&id, &entry) {
                            repo.abandon_backup(&backup).await?;
                            return Err(forbidden());
                        }
                        Ok((file, backup))
                    }
                    .await;
                    let mut state = entry.borrow_mut();
                    let Direction::Send(out) = &mut state.direction else {
                        return Err(forbidden());
                    };
                    out.preparing = false;
                    let (file, backup) = result?;
                    if let Some(old) = out.file.replace(PreparedArchive {
                        hash: token_hash(&file),
                        backup,
                    }) {
                        let repo = repo.clone();
                        tokio::task::spawn_local(async move {
                            let _ = repo.abandon_backup(&old.backup).await;
                        });
                    }
                    Ok(Json(json!({"fileToken":file})).into_response())
                } else {
                    let mut grains = repo.transfer_grains(&session.token).await?;
                    let state = entry.borrow();
                    let Direction::Send(out) = &state.direction else {
                        return Err(forbidden());
                    };
                    grains.retain(|grain| out.grains.contains(&grain.id));
                    if !self.active(&id, &entry) {
                        return Err(forbidden());
                    }
                    Ok(
                        Json(json!({"isSansdtormTransferList":true,"grains":grains}))
                            .into_response(),
                    )
                }
            }
        }
    }

    async fn control(
        self: Rc<Self>,
        session: Session,
        account: String,
        action: Action,
    ) -> Result<Value> {
        let repo = session.repository.as_ref().ok_or_else(unavailable)?;
        if matches!(action, Action::Accept { .. }) {
            crate::restore::refresh_ldap_quota(&session).await?;
        }
        let id = repo
            .transfer_account(&session.token, matches!(action, Action::Accept { .. }))
            .await?;
        if id != account {
            return Err(forbidden());
        }
        self.expire();
        let existing = self.accounts.borrow().get(&id).cloned();
        if matches!(action, Action::Offer { .. } | Action::Accept { .. }) && existing.is_some() {
            return Err(invalid("Finish the current transfer first."));
        }
        match action {
            Action::Offer { destination } => {
                if !valid_origin(&destination) || destination == session.origin {
                    return Err(invalid("Enter another Sandstorm server’s HTTPS origin."));
                }
                let token = auth::secret().map_err(|_| unavailable())?;
                let grains = repo.transfer_grains(&session.token).await?;
                if grains.is_empty() {
                    return Err(invalid("You have no active grains to transfer."));
                }
                let out = Outgoing {
                    grains: grains.into_iter().map(|grain| grain.id).collect(),
                    session,
                    destination: destination.clone(),
                    hash: token_hash(&token),
                    preparing: false,
                    file: None,
                };
                self.insert(id, Direction::Send(Box::new(out)))?;
                return Ok(json!({"destination":destination,"token":token}));
            }
            Action::Accept { source, token } => {
                if !valid_origin(&source) || source == session.origin || !auth::valid(&token) {
                    return Err(invalid("Invalid transfer invitation."));
                }
                let items = download::list(repo, &source, &token).await?;
                let incoming = Incoming {
                    source,
                    token,
                    items,
                    running: false,
                    current: None,
                    stop: Default::default(),
                };
                repo.transfer_account(&session.token, true).await?;
                self.insert(id.clone(), Direction::Receive(incoming))?;
            }
            Action::Cancel => {
                if let Some(entry) = self.accounts.borrow_mut().remove(&id) {
                    if let Direction::Receive(input) = &entry.borrow().direction {
                        input.stop.cancel();
                        download::revoke(repo.clone(), input);
                    }
                }
                return Ok(json!({}));
            }
            Action::Status => {}
            other => {
                let entry = existing.ok_or_else(forbidden)?;
                let mut state = entry.borrow_mut();
                let Direction::Receive(input) = &mut state.direction else {
                    return Err(forbidden());
                };
                match other {
                    Action::Select { id, selected } => {
                        for item in &mut input.items {
                            if item.local_id.is_none()
                                && id.as_ref().is_none_or(|k| k == &item.grain.id)
                            {
                                item.selected = selected;
                            }
                        }
                    }
                    Action::Retry => {
                        for item in &mut input.items {
                            item.error = None;
                        }
                    }
                    Action::Pause => {
                        input.running = false;
                        input.stop.cancel();
                    }
                    Action::Start => {
                        if !input.running {
                            if input.current.is_some() {
                                return Err(invalid("Wait for the current grain to finish."));
                            }
                            input.stop = Default::default();
                            input.running = true;
                            tokio::task::spawn_local(self.clone().copy_queue(
                                id.clone(),
                                entry.clone(),
                                session,
                            ));
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
        let accounts = self.accounts.borrow();
        let Some(entry) = accounts.get(&id) else {
            return Ok(json!({}));
        };
        let state = entry.borrow();
        Ok(match &state.direction {
            Direction::Send(out) => json!({"destination":out.destination}),
            Direction::Receive(input) => {
                json!({"source":input.source,"items":input.items,"running":input.running,"current":input.current})
            }
        })
    }

    fn insert(&self, id: String, direction: Direction) -> Result<()> {
        let mut accounts = self.accounts.borrow_mut();
        if accounts.contains_key(&id) {
            return Err(invalid("Finish the current transfer first."));
        }
        accounts.insert(
            id,
            Rc::new(RefCell::new(Transfer {
                direction,
                expires: Instant::now() + LIFETIME,
            })),
        );
        Ok(())
    }
}
