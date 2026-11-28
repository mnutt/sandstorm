use crate::{
    bridge::Bridge,
    grain::View,
    session::Session,
    shell_capnp::{shared_session, shared_shell},
};
use serde_json::{json, Value};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
    time::Duration,
};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkInfo {
    title: Option<String>,
    guests_allowed: bool,
    signed_in: bool,
    account_name: String,
    account_picture_url: String,
}

#[derive(Clone)]
pub struct SharedShell {
    bridge: Bridge,
    repository: Option<std::sync::Arc<crate::repository::Repository>>,
    storage_usage: Option<Rc<crate::storage_usage::StorageUsage>>,
    account: Option<Session>,
    key: String,
    origin: String,
    busy: Rc<Cell<bool>>,
    session_row: Rc<OnceCell<SharedRow>>,
    phase: Rc<Cell<Phase>>,
    bridge_opened: Rc<Cell<bool>>,
    signed_in: Rc<Cell<bool>>,
    ended: tokio::sync::watch::Sender<bool>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fresh,
    Opening,
    Active,
    Closed,
}

#[derive(Clone)]
struct SharedRow {
    id: String,
    webkey_hash: String,
    reveal_identity: bool,
    native_session: bool,
}
impl SharedRow {
    // Complex sharing graphs still need the bridge's validated readiness wait.
    async fn can_observe(
        &self,
        repo: &crate::repository::Repository,
        account: Option<&Session>,
    ) -> Result<bool, crate::application_error::Error> {
        let Some((_, guests_allowed)) = repo.inspect_shared_link_hash(&self.webkey_hash).await?
        else {
            return Ok(false);
        };
        if self.reveal_identity {
            account
                .ok_or(crate::repository::Error::Unauthorized)?
                .info()
                .await?;
        } else if !guests_allowed {
            return Err(crate::repository::Error::SharedLinkUnavailable.into());
        }
        Ok(true)
    }
}
struct Busy<'a>(&'a Cell<bool>);
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
impl SharedShell {
    pub fn new(
        bridge: Bridge,
        repository: Option<std::sync::Arc<crate::repository::Repository>>,
        storage_usage: Option<Rc<crate::storage_usage::StorageUsage>>,
        account: Option<Session>,
        origin: String,
    ) -> capnp::Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| capnp::Error::failed("Cannot create shared scope".into()))?;
        Ok(Self {
            bridge,
            origin,
            storage_usage,
            repository,
            account,
            key: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            busy: Rc::new(Cell::new(false)),
            session_row: Default::default(),
            phase: Rc::new(Cell::new(Phase::Fresh)),
            bridge_opened: Rc::new(Cell::new(false)),
            signed_in: Rc::new(Cell::new(false)),
            ended: tokio::sync::watch::channel(false).0,
        })
    }
    async fn call(
        &self,
        action: &str,
        mut input: Value,
    ) -> Result<Value, crate::application_error::Error> {
        input["scope"] = json!(self.key);
        if let Some(account) = &self.account {
            input["accountToken"] = json!(account.token);
        }
        self.bridge.call(action, input).await
    }
    async fn inspect_link(
        &self,
        webkey: &str,
    ) -> Result<LinkInfo, crate::application_error::Error> {
        if let Some(repo) = &self.repository {
            if let Some((title, guests_allowed)) = repo.inspect_shared_link(webkey).await? {
                let account = match &self.account {
                    Some(session) => match session.info().await {
                        Ok(info) => Some(info.account),
                        Err((axum::http::StatusCode::UNAUTHORIZED, _)) => None,
                        Err(error) => return Err(error),
                    },
                    None => None,
                };
                let signed_in = account.is_some();
                let (account_name, account_picture_url) =
                    account.map(|a| (a.name, a.picture_url)).unwrap_or_default();
                return Ok(LinkInfo {
                    title: Some(title),
                    guests_allowed,
                    signed_in,
                    account_name,
                    account_picture_url,
                });
            }
        }
        let value = self
            .call("inspectSharedGrain", json!({"webkey":webkey}))
            .await?;
        serde_json::from_value(value).map_err(|_| {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "Invalid sharing response".into(),
            )
        })
    }

    fn revealed_login(
        &self,
        reveal: bool,
    ) -> Result<Option<&str>, crate::application_error::Error> {
        if reveal {
            Ok(Some(
                &self
                    .account
                    .as_ref()
                    .ok_or(crate::repository::Error::Unauthorized)?
                    .token,
            ))
        } else {
            Ok(None)
        }
    }

    async fn open_view(
        &self,
        webkey: &str,
        reveal: bool,
    ) -> Result<(View, bool), crate::application_error::Error> {
        if let Some(repo) = &self.repository {
            let login = self.revealed_login(reveal)?;
            if let Some(view) = repo
                .issue_shared_session(webkey, &self.key, &self.origin, login)
                .await?
            {
                return Ok((view, true));
            }
        }
        self.bridge_opened.set(true);
        let value = self
            .call(
                "openSharedGrain",
                json!({"webkey":webkey,"revealIdentity":reveal}),
            )
            .await?;
        let view = serde_json::from_value(value).map_err(|_| {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "Invalid shared session".into(),
            )
        })?;
        Ok((view, false))
    }

    pub async fn close(&self) {
        self.ended.send_replace(true);
        if self.phase.replace(Phase::Closed) == Phase::Active {
            self.release_session().await;
        }
        // An opening task releases its own session once it knows the result.
    }

    async fn release_session(&self) {
        if let (Some(repo), Some(row)) = (&self.repository, self.session_row.get()) {
            match repo.discard_shared_session(&row.id, &row.webkey_hash).await {
                Ok(()) => {
                    if row.native_session {
                        return;
                    }
                    // The gateway session is gone. Release Meteor's in-memory
                    // scope too; its lease sweeper covers a lost notification.
                    let shell = self.clone();
                    tokio::task::spawn_local(async move {
                        let _ = shell.call("closeSharedGrain", json!({})).await;
                    });
                    return;
                }
                Err(error) => eprintln!("Rust shell shared session cleanup: {error}"),
            }
        }
        if self.bridge_opened.get() {
            let _ = self.call("closeSharedGrain", json!({})).await;
        }
    }
    async fn finish_open(
        self: Rc<Self>,
        webkey: String,
        reveal: bool,
    ) -> Result<(View, SharedLease), crate::application_error::Error> {
        let opened = self
            .open_view(&webkey, reveal)
            .await
            .and_then(|(view, native)| {
                if self.repository.is_some() {
                    if view.lease.is_empty() {
                        return Err((
                            axum::http::StatusCode::BAD_GATEWAY,
                            "Missing shared session ID".into(),
                        ));
                    }
                    let _ = self.session_row.set(SharedRow {
                        id: view.lease.clone(),
                        webkey_hash: crate::repository::token_hash(&webkey),
                        reveal_identity: reveal,
                        native_session: native,
                    });
                }
                Ok(view)
            });
        let error = match opened {
            Ok(view) if self.phase.get() == Phase::Opening => {
                self.phase.set(Phase::Active);
                return Ok((view, SharedLease(self)));
            }
            Ok(_) => crate::repository::Error::GrainUnavailable.into(),
            Err(error) => error,
        };
        self.phase.set(Phase::Closed);
        self.ended.send_replace(true);
        self.release_session().await;
        Err(error)
    }

    async fn renew(&self) -> Result<(), crate::application_error::Error> {
        let input = match (self.repository.as_ref(), self.session_row.get()) {
            (Some(repo), Some(row)) if row.native_session => {
                use crate::repository::SharedRenewal;
                match repo
                    .try_renew_shared_session(
                        &row.id,
                        &self.key,
                        &row.webkey_hash,
                        self.revealed_login(row.reveal_identity)?,
                    )
                    .await?
                {
                    SharedRenewal::Renewed => return Ok(()),
                    SharedRenewal::RefreshStorage(owner) => {
                        if let Some(storage) = &self.storage_usage {
                            storage.refresh(owner);
                            return Ok(());
                        }
                    }
                    SharedRenewal::RequiresBridge => {}
                }
                json!({"nativeSession":row.id,"revealIdentity":row.reveal_identity})
            }
            _ => json!({}),
        };
        self.call("keepSharedGrain", input).await?;
        Ok(())
    }

    pub async fn maintain(&self) {
        let started = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if self.phase.get() != Phase::Active
                && started.elapsed().as_secs() >= if self.signed_in.get() { 120 } else { 30 }
            {
                return;
            }
            if self.phase.get() == Phase::Active && self.renew().await.is_err() {
                return;
            }
        }
    }
}
impl shared_shell::Server for SharedShell {
    async fn inspect(
        self: Rc<Self>,
        params: shared_shell::InspectParams,
        mut results: shared_shell::InspectResults,
    ) -> capnp::Result<()> {
        if self.busy.replace(true) {
            return crate::workflow::failure(
                (
                    axum::http::StatusCode::CONFLICT,
                    "Request already pending".into(),
                ),
                results.get().init_result().init_failure(),
            );
        }
        let _busy = Busy(&self.busy);
        let webkey = params.get()?.get_webkey()?.to_str()?;
        let info = match self.inspect_link(webkey).await {
            Ok(value) => value,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        self.signed_in.set(info.signed_in);
        let mut out = results.get().init_result().init_value();
        out.set_title(info.title.as_deref().unwrap_or("Shared grain"));
        out.set_guests_allowed(info.guests_allowed);
        out.set_signed_in(info.signed_in);
        out.set_account_picture_url(info.account_picture_url.as_str());
        out.set_account_name(info.account_name.as_str());
        Ok(())
    }
    async fn open(
        self: Rc<Self>,
        params: shared_shell::OpenParams,
        mut results: shared_shell::OpenResults,
    ) -> capnp::Result<()> {
        if self.busy.replace(true) {
            return crate::workflow::failure(
                (
                    axum::http::StatusCode::CONFLICT,
                    "Request already pending".into(),
                ),
                results.get().init_result().init_failure(),
            );
        }
        let _busy = Busy(&self.busy);
        if self.phase.get() != Phase::Fresh {
            return crate::workflow::failure(
                (
                    axum::http::StatusCode::CONFLICT,
                    "Reopen this sharing link to start a new session".into(),
                ),
                results.get().init_result().init_failure(),
            );
        }
        let input = params.get()?;
        let webkey = input.get_webkey()?.to_str()?;
        self.phase.set(Phase::Opening);
        // The session write can commit after the RPC is cancelled. Let it finish
        // and give the task result a lease whose Drop handles an abandoned reply.
        let opening = tokio::task::spawn_local(
            self.clone()
                .finish_open(webkey.to_owned(), input.get_reveal_identity()),
        );
        let (view, lease) = match opening
            .await
            .map_err(|_| capnp::Error::failed("Shared session task stopped".into()))?
        {
            Ok(opened) => opened,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let mut out = results.get().init_result().init_value();
        out.set_session(capnp_rpc::new_client(lease));
        let mut out = out.init_view();
        out.set_grain_id(&view.grain_id);
        out.set_origin(&view.origin);
        out.set_url(&view.url);
        out.set_title(&view.title);
        out.set_owner_title(&view.owner_title);
        out.set_main_href(&view.main_href);
        out.set_icon_src(&view.icon_src);
        Ok(())
    }
}
struct SharedLease(Rc<SharedShell>);
impl shared_session::Server for SharedLease {
    async fn when_ready(
        self: Rc<Self>,
        _: shared_session::WhenReadyParams,
        mut results: shared_session::WhenReadyResults,
    ) -> capnp::Result<()> {
        let bridge = self.0.bridge.clone();
        let input = json!({"scope":self.0.key});
        let ended = self.0.ended.subscribe();
        let native = self
            .0
            .repository
            .clone()
            .zip(self.0.session_row.get().cloned());
        let account = self.0.account.clone();
        drop(self);
        let wait = async {
            if let Some((repo, row)) = native {
                if row.can_observe(&repo, account.as_ref()).await? {
                    repo.session_response(&row.id, Some(&row.webkey_hash))
                        .await?;
                    if row.can_observe(&repo, account.as_ref()).await? {
                        return Ok(());
                    }
                }
                if row.native_session {
                    return Err(crate::repository::Error::SharedLinkUnavailable.into());
                }
            }
            crate::readiness::wait(&bridge, "waitSharedGrainResponse", input, ended.clone()).await
        };
        let mut closed = ended.clone();
        let result = tokio::select! {
            biased;
            _ = closed.wait_for(|closed| *closed) => Err(crate::repository::Error::GrainUnavailable.into()),
            result = wait => result,
        };
        match result {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn close(
        self: Rc<Self>,
        _: shared_session::CloseParams,
        _: shared_session::CloseResults,
    ) -> capnp::Result<()> {
        // Explicit close must finish even if its caller disconnects mid-write.
        let shell = self.0.clone();
        tokio::task::spawn_local(async move { shell.close().await })
            .await
            .map_err(|_| capnp::Error::failed("Shared session cleanup stopped".into()))
    }
}
impl Drop for SharedLease {
    fn drop(&mut self) {
        let shell = self.0.clone();
        tokio::task::spawn_local(async move {
            shell.close().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn disconnect_during_shared_open_releases_the_completed_session() {
        tokio::task::LocalSet::new().run_until(async {
            let path = std::env::temp_dir().join(format!("rust-shared-open-{}.sock", std::process::id()));
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            let entered = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            let closed = Arc::new(Notify::new());
            let open = {
                let entered = entered.clone();
                let resume = resume.clone();
                move || async move {
                    entered.notify_one();
                    resume.notified().await;
                    Json(json!({"lease":"session", "grainId":"grain", "origin":"https://grain.test", "url":"/"}))
                }
            };
            let close = {
                let closed = closed.clone();
                move || async move {
                    closed.notify_one();
                    Json(json!({}))
                }
            };
            let app = Router::new().route("/openSharedGrain", post(open)).route("/closeSharedGrain", post(close));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let shell = SharedShell::new(Bridge::new(path.clone()).unwrap(), None, None, None, "https://shell.test".into()).unwrap();
            let client: shared_shell::Client = capnp_rpc::new_client(shell.clone());
            let mut req = client.open_request();
            req.get().set_webkey("key");
            let response = tokio::task::spawn_local(req.send().promise);
            let timeout = Duration::from_secs(3);
            tokio::time::timeout(timeout, entered.notified()).await.unwrap();
            shell.close().await;
            resume.notify_one();
            let response = tokio::time::timeout(timeout, response).await.unwrap().unwrap().unwrap();
            assert!(response.get().unwrap().get_result().unwrap().has_failure());
            tokio::time::timeout(timeout, closed.notified()).await.unwrap();
            assert!(shell.phase.get() == Phase::Closed);
            server.abort();
            std::fs::remove_file(path).unwrap();
        }).await;
    }
}
