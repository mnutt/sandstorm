//! MongoDB holds the queue. The LocalSet owns live sessions, archive handles
//! and cancellable workers, all keyed by an immutable transfer ID.
use crate::repository::{Transfer, TransferCopy, TransferData};
use mongodb::bson::DateTime;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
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
use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, time::Duration};
use tokio::sync::{mpsc, oneshot};

pub(crate) const MAX_GRAINS: usize = 10000;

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

#[derive(Clone, Serialize, Deserialize)]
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
#[derive(Deserialize)]
struct Command {
    #[serde(rename = "transferId")]
    id: Option<String>,
    #[serde(flatten)]
    action: Action,
}
enum Operation {
    Control(Box<Session>, String, Command),
    List(String),
    Prepare(String, String),
    Revoke(String),
    Download(String),
}
pub(crate) struct Request(Operation, oneshot::Sender<Response>);

struct Outgoing {
    session: Session,
    expires: DateTime,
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

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub(crate) grain: Grain,
    pub(crate) selected: bool,
    pub(crate) local_id: Option<String>,
    pub(crate) error: Option<String>,
}
struct Worker {
    stop: CancellationToken,
    current: Option<String>,
    expires: DateTime,
}
struct Registry {
    repo: Arc<Repository>,
    sources: RefCell<HashMap<String, Outgoing>>,
    workers: RefCell<HashMap<String, Worker>>,
    directory: PathBuf,
}

fn valid_origin(origin: &str) -> bool {
    reqwest::Url::parse(origin).is_ok_and(|url| {
        url.origin().ascii_serialization() == origin && crate::proxy_host(origin).is_ok()
    })
}
pub(crate) async fn run(
    mut requests: mpsc::Receiver<Request>,
    directory: Option<PathBuf>,
    repo: Option<Arc<Repository>>,
) {
    let (Some(directory), Some(repo)) = (directory, repo) else {
        return;
    };
    let registry = Rc::new(Registry {
        directory,
        repo,
        sources: Default::default(),
        workers: Default::default(),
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
        self.sources
            .borrow_mut()
            .retain(|_, out| out.expires > DateTime::now());
        for worker in self.workers.borrow().values() {
            if worker.expires <= DateTime::now() {
                worker.stop.cancel();
            }
        }
    }

    fn active(&self, id: &str) -> bool {
        self.sources
            .borrow()
            .get(id)
            .is_some_and(|out| out.expires > DateTime::now())
    }
    async fn handle(self: Rc<Self>, op: Operation) -> Result<Response> {
        use axum::response::IntoResponse;
        match op {
            Operation::Control(session, account, action) => {
                Ok(Json(self.control(*session, account, action).await?).into_response())
            }
            Operation::Revoke(hash) => {
                self.repo.revoke_offer(&hash).await?;
                self.sources.borrow_mut().retain(|_, out| out.hash != hash);
                Ok(StatusCode::OK.into_response())
            }
            Operation::Download(file) => {
                let hash = token_hash(&file);
                let (id, session, backup) = self
                    .sources
                    .borrow()
                    .iter()
                    .find_map(|(id, out)| {
                        let file = out.file.as_ref()?;
                        (out.expires > DateTime::now() && file.hash == hash)
                            .then(|| (id.clone(), out.session.clone(), file.backup.clone()))
                    })
                    .ok_or_else(forbidden)?;
                if !self.repo.offer_active(&id).await? {
                    return Err(forbidden());
                }
                // Mongo atomically claims the archive. Keep the reference through
                // transient failures and never remove a newer preparation.
                let response =
                    crate::backup::download_for_session(&session, &self.directory, &backup).await;
                if response.status().is_success() {
                    if let Some(out) = self.sources.borrow_mut().get_mut(&id) {
                        out.file.take_if(|file| file.hash == hash);
                    }
                }
                Ok(response)
            }
            Operation::List(ref hash) | Operation::Prepare(ref hash, _) => {
                let (id, session) = {
                    let mut sources = self.sources.borrow_mut();
                    let (id, out) = sources
                        .iter_mut()
                        .find(|(_, out)| out.hash == *hash && out.expires > DateTime::now())
                        .ok_or_else(forbidden)?;
                    if let Operation::Prepare(_, ref grain) = op {
                        if !out.grains.contains(grain) {
                            return Err(forbidden());
                        }
                        if out.preparing {
                            return Err(invalid("Already preparing a backup."));
                        }
                        out.preparing = true;
                    }
                    (id.clone(), out.session.clone())
                };
                let repo = session.repository.as_ref().ok_or_else(unavailable)?;
                if let Operation::Prepare(_, grain) = op {
                    let result = async {
                        if !repo.offer_active(&id).await? {
                            return Err(forbidden());
                        }
                        let file = auth::secret().map_err(|_| unavailable())?;
                        repo.transfer_account(&session.token, false).await?;
                        let backup = session.prepare_backup(&grain).await?;
                        if !self.active(&id) {
                            repo.abandon_backup(&backup).await?;
                            return Err(forbidden());
                        }
                        Ok((file, backup))
                    }
                    .await;
                    let mut sources = self.sources.borrow_mut();
                    let Some(out) = sources.get_mut(&id) else {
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
                    if !repo.offer_active(&id).await? {
                        return Err(forbidden());
                    }
                    let sources = self.sources.borrow();
                    let Some(out) = sources.get(&id) else {
                        return Err(forbidden());
                    };
                    grains.retain(|grain| out.grains.contains(&grain.id));
                    if !self.active(&id) {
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
        Command { id, action }: Command,
    ) -> Result<Value> {
        let repo = &self.repo;
        let accepting = matches!(action, Action::Accept { .. });
        if accepting {
            crate::restore::refresh_ldap_quota(&session).await?;
        }
        if repo.transfer_account(&session.token, accepting).await? != account {
            return Err(forbidden());
        }
        self.expire();
        let existing = repo.transfer(&account).await?;
        if matches!(action, Action::Offer { .. } | Action::Accept { .. }) && existing.is_some() {
            return Err(invalid("Finish the current transfer first."));
        }
        match action {
            Action::Status => return Ok(self.status(existing, &session)),
            Action::Offer { destination } => {
                if !valid_origin(&destination) || destination == session.origin {
                    return Err(invalid("Enter another Sandstorm server’s HTTPS origin."));
                }
                let token = auth::secret().map_err(|_| unavailable())?;
                let grains = repo.transfer_grains(&session.token).await?;
                if grains.is_empty() {
                    return Err(invalid("You have no active grains to transfer."));
                }
                let record = repo
                    .create_transfer(
                        &account,
                        TransferData::Send {
                            destination,
                            hash: token_hash(&token),
                            login: token_hash(&session.token),
                            grains: grains.into_iter().map(|g| g.id).collect(),
                        },
                    )
                    .await?;
                let mut response = self.status(Some(record), &session);
                response["token"] = json!(token);
                return Ok(response);
            }
            Action::Accept { source, token } => {
                if !valid_origin(&source) || source == session.origin || !auth::valid(&token) {
                    return Err(invalid("Invalid transfer invitation."));
                }
                let items = download::list(repo, &source, &token).await?;
                repo.transfer_account(&session.token, true).await?;
                let record = repo
                    .create_transfer(
                        &account,
                        TransferData::Receive {
                            source,
                            token,
                            items,
                            revoking: false,
                            revoked: false,
                        },
                    )
                    .await?;
                return Ok(self.status(Some(record), &session));
            }
            action => {
                let record = existing
                    .filter(|t| Some(&t.id) == id.as_ref())
                    .ok_or_else(|| invalid("The transfer changed. Refresh status."))?;
                let id = record.id;
                if matches!(action, Action::Cancel) {
                    if let TransferData::Receive {
                        source,
                        token,
                        revoked: false,
                        ..
                    } = record.data
                    {
                        if !self.revoke(&account, &id, &source, &token).await? {
                            return Ok(self.status(repo.transfer(&account).await?, &session));
                        }
                    }
                    repo.remove_transfer(&account, &id).await?;
                    self.sources.borrow_mut().remove(&id);
                    return Ok(json!({}));
                }
                if !matches!(
                    record.data,
                    TransferData::Receive {
                        revoking: false,
                        ..
                    }
                ) {
                    return Err(forbidden());
                }
                match action {
                    Action::Select {
                        id: grain,
                        selected,
                    } => {
                        repo.select_transfer(&account, &id, grain.as_deref(), selected)
                            .await?
                    }
                    Action::Retry => repo.retry_transfer(&account, &id).await?,
                    Action::Pause => self.stop(&id),
                    Action::Start => {
                        if let std::collections::hash_map::Entry::Vacant(slot) =
                            self.workers.borrow_mut().entry(id.clone())
                        {
                            let stop = CancellationToken::new();
                            slot.insert(Worker {
                                stop: stop.clone(),
                                current: None,
                                expires: record.expires,
                            });
                            let registry = self.clone();
                            let account = account.clone();
                            let session = session.clone();
                            tokio::task::spawn_local(async move {
                                let _ = registry.copy_queue(&account, &id, session, stop).await;
                                registry.workers.borrow_mut().remove(&id);
                            });
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(self.status(repo.transfer(&account).await?, &session))
    }
    fn stop(&self, id: &str) {
        if let Some(worker) = self.workers.borrow().get(id) {
            worker.stop.cancel()
        }
    }

    fn status(&self, record: Option<Transfer>, session: &Session) -> Value {
        let Some(Transfer {
            id, expires, data, ..
        }) = record
        else {
            return json!({});
        };
        match data {
            TransferData::Send {
                destination,
                login,
                grains,
                hash,
            } => {
                if login == token_hash(&session.token) {
                    self.sources
                        .borrow_mut()
                        .entry(id.clone())
                        .or_insert_with(|| Outgoing {
                            session: session.clone(),
                            hash,
                            expires,
                            grains: grains.into_iter().collect(),
                            preparing: false,
                            file: None,
                        });
                }
                json!({"id":id,"destination":destination})
            }
            TransferData::Receive {
                source,
                items,
                revoking,
                revoked,
                ..
            } => {
                let workers = self.workers.borrow();
                let worker = workers.get(&id);
                json!({"id":id,"source":source,"items":items,"running":worker.is_some_and(|w|!w.stop.is_cancelled()),
                    "current":worker.and_then(|w|w.current.as_ref()),"revoking":revoking,"revoked":revoked,"active":worker.is_some()})
            }
        }
    }
}
