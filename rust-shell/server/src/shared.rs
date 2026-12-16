use crate::{
    grain::View,
    repository::{Error, Repository, SharedRenewal},
    session::Session,
    shell_capnp::{shared_session, shared_shell},
};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

struct LinkInfo {
    can_save: bool,
    saved: bool,
    title: String,
    guests_allowed: bool,
    signed_in: bool,
    account_name: String,
    account_picture_url: String,
}

#[derive(Clone)]
pub(crate) struct StandaloneBinding {
    pub domain: String,
    pub token_hash: String,
    pub cookie: Option<String>,
    pub login_key: Option<String>,
}
#[derive(Clone)]
pub struct SharedShell {
    repository: Arc<Repository>,
    storage_usage: Option<Rc<crate::storage_usage::StorageUsage>>,
    login_key: Option<String>,
    key: String,
    origin: String,
    standalone: Option<StandaloneBinding>,
    busy: Rc<Cell<bool>>,
    offer_wait: Rc<crate::grain::OfferWait>,
    session_row: Rc<OnceCell<SharedRow>>,
    phase: Rc<Cell<Phase>>,
    signed_in: Rc<Cell<bool>>,
    ended: tokio::sync::watch::Sender<bool>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fresh,
    Opening,
    Recovering,
    Detached,
    Active,
    Closed,
}

#[derive(Clone)]
struct SharedRow {
    grain: String,
    id: String,
    webkey: String,
    webkey_hash: String,
    reveal_identity: bool,
    resume_generation: Option<u32>,
}
impl SharedRow {
    async fn authorize(
        &self,
        repo: &Repository,
        login_key: Option<&str>,
    ) -> Result<(), crate::application_error::Error> {
        let (_, guests_allowed, _) = repo
            .inspect_shared_link_hash(&self.webkey_hash)
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        if self.reveal_identity {
            repo.session_by_key(login_key.ok_or(Error::Unauthorized)?)
                .await?;
        } else if !guests_allowed {
            return Err(crate::repository::Error::SharedLinkUnavailable.into());
        }
        Ok(())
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
        repository: Arc<Repository>,
        storage_usage: Option<Rc<crate::storage_usage::StorageUsage>>,
        account: Option<Session>,
        origin: String,
    ) -> capnp::Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| capnp::Error::failed("Cannot create shared scope".into()))?;
        Ok(Self {
            origin,
            standalone: None,
            storage_usage,
            repository,
            login_key: account.map(|s| crate::repository::hash(&s.token)),
            key: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            busy: Rc::new(Cell::new(false)),
            offer_wait: Default::default(),
            session_row: Default::default(),
            phase: Rc::new(Cell::new(Phase::Fresh)),
            signed_in: Rc::new(Cell::new(false)),
            ended: tokio::sync::watch::channel(false).0,
        })
    }
    pub(crate) fn bind_standalone(&mut self, binding: StandaloneBinding) {
        self.login_key = binding.login_key.clone();
        self.standalone = Some(binding);
    }
    fn mount(&self) -> crate::repository::SharedMount<'_> {
        crate::repository::SharedMount {
            origin: &self.origin,
            domain: self.standalone.as_ref().map(|s| s.domain.as_str()),
            cookie: self.standalone.as_ref().and_then(|s| s.cookie.as_deref()),
        }
    }

    async fn webkey(&self, supplied: &str) -> Result<String, Error> {
        match &self.standalone {
            Some(binding) if supplied.is_empty() => {
                let key = self
                    .repository
                    .standalone_token(&binding.domain)
                    .await?
                    .filter(|key| crate::repository::token_hash(key) == binding.token_hash)
                    .ok_or(Error::SharedLinkUnavailable)?;
                Ok(key)
            }
            Some(_) => Err(Error::SharedLinkUnavailable),
            None => Ok(supplied.to_owned()),
        }
    }

    // A delegated login authorizes identity reveal. The custom domain's bearer
    // independently authorizes guest access, even after that login ends.
    async fn available_login(&self, webkey: &str) -> Result<Option<&str>, Error> {
        let Some(login) = self.login_key.as_deref() else {
            return Ok(None);
        };
        if let Some(binding) = &self.standalone {
            let Some(cookie) = binding.cookie.as_deref() else {
                return Ok(None);
            };
            if self
                .repository
                .standalone_login_key(&self.origin, cookie, webkey)
                .await?
                .as_deref()
                != Some(login)
            {
                return Ok(None);
            }
        }
        Ok(Some(login))
    }

    async fn inspect_link(
        &self,
        webkey: &str,
    ) -> Result<LinkInfo, crate::application_error::Error> {
        let (title, guests_allowed, can_save) = self
            .repository
            .inspect_shared_link(webkey)
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        let account = match self.available_login(webkey).await? {
            Some(key) => match self.repository.shared_visitor(key, webkey).await {
                Ok(info) => Some(info),
                Err(Error::Unauthorized) => None,
                Err(error) => return Err(error.into()),
            },
            None => None,
        };
        let signed_in = account.is_some();
        let (account_name, account_picture_url, saved) = account.unwrap_or_default();
        Ok(LinkInfo {
            can_save,
            saved: saved && can_save,
            title,
            guests_allowed,
            signed_in,
            account_name,
            account_picture_url,
        })
    }

    fn revealed_login(&self, reveal: bool) -> Result<Option<&str>, Error> {
        if reveal {
            Ok(Some(self.login_key.as_deref().ok_or(Error::Unauthorized)?))
        } else {
            Ok(None)
        }
    }

    pub fn detach(&self) {
        if !*self.ended.borrow()
            && (self.phase.get() == Phase::Recovering
                || (self.phase.get() == Phase::Active
                    && self
                        .session_row
                        .get()
                        .is_some_and(|r| r.resume_generation.is_some())))
        {
            self.phase.set(Phase::Detached);
            self.ended.send_replace(true);
        }
    }

    pub async fn close(&self) {
        self.ended.send_replace(true);
        if self.phase.get() == Phase::Detached {
            return;
        }
        if self.phase.replace(Phase::Closed) == Phase::Active {
            self.release_session().await;
        }
        // An opening task releases its own session once it knows the result.
    }

    async fn release_session(&self) {
        if let Some(row) = self.session_row.get() {
            if let Err(error) = self
                .repository
                .release_shared_session(&row.id, &row.webkey_hash, row.resume_generation)
                .await
            {
                eprintln!("Rust shell shared session cleanup: {error}");
            }
        }
    }
    async fn finish_open(
        self: Rc<Self>,
        webkey: String,
        reveal: bool,
        resume: Option<crate::repository::Resume>,
    ) -> Result<(View, SharedLease), crate::application_error::Error> {
        let opened = async {
            self.repository
                .open_shared_session(
                    &webkey,
                    &self.key,
                    self.mount(),
                    self.revealed_login(reveal)?,
                    resume.as_ref(),
                )
                .await?
                .ok_or(Error::SharedLinkUnavailable)
        }
        .await;
        if let Ok(view) = &opened {
            let _ = self.session_row.set(SharedRow {
                grain: view.grain_id.clone(),
                id: view.lease.clone(),
                webkey_hash: crate::repository::token_hash(&webkey),
                webkey,
                reveal_identity: reveal,
                resume_generation: resume.map(|r| r.generation),
            });
        }
        let error = match opened {
            Ok(view) if matches!(self.phase.get(), Phase::Opening | Phase::Recovering) => {
                self.phase.set(Phase::Active);
                return Ok((view, SharedLease(self)));
            }
            Ok(_) if self.phase.get() == Phase::Detached => {
                return Err(Error::GrainUnavailable.into())
            }
            Ok(_) => Error::GrainUnavailable,
            Err(error) => error,
        };
        self.phase.set(Phase::Closed);
        self.ended.send_replace(true);
        self.release_session().await;
        Err(error.into())
    }

    async fn renew(&self) -> Result<&str, crate::application_error::Error> {
        let row = self.session_row.get().ok_or(Error::GrainUnavailable)?;
        if self.standalone.is_some()
            && crate::repository::token_hash(&self.webkey("").await?) != row.webkey_hash
        {
            return Err(Error::SharedLinkUnavailable.into());
        }
        if row.reveal_identity && self.available_login(&row.webkey).await?.is_none() {
            return Err(Error::Unauthorized.into());
        }
        match self
            .repository
            .try_renew_shared_session(
                &row.id,
                &self.key,
                &row.webkey_hash,
                self.revealed_login(row.reveal_identity)?,
            )
            .await?
        {
            SharedRenewal::Renewed => (),
            SharedRenewal::RefreshStorage(owner) => {
                if let Some(storage) = &self.storage_usage {
                    storage.refresh(owner);
                }
            }
            SharedRenewal::Denied => return Err(Error::SharedLinkUnavailable.into()),
        }
        Ok(&row.grain)
    }

    pub async fn maintain(&self, backend: Option<&crate::backend::Backend>) {
        let mut keep_alive = crate::backend::GrainKeepAlive::default();
        let started = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if self.phase.get() != Phase::Active
                && started.elapsed().as_secs() >= if self.signed_in.get() { 120 } else { 30 }
            {
                return;
            }
            if self.phase.get() == Phase::Active {
                let Ok(grain) = self.renew().await else {
                    if let Some(SharedRow {
                        id,
                        resume_generation: Some(generation),
                        ..
                    }) = self.session_row.get()
                    {
                        if self
                            .repository
                            .expired_recoverable_view(id, *generation)
                            .await
                        {
                            self.detach();
                        }
                    }
                    return;
                };
                if *self.ended.borrow() {
                    return;
                }
                if let Some(backend) = backend {
                    keep_alive.refresh(backend, grain).await;
                }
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
        let info = match async {
            let key = self.webkey(webkey).await?;
            self.inspect_link(&key).await
        }
        .await
        {
            Ok(value) => value,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        self.signed_in.set(info.signed_in);
        let mut out = results.get().init_result().init_value();
        out.set_title(&info.title);
        out.set_saved(info.saved);
        out.set_can_save(info.can_save);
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
        let webkey = match self.webkey(input.get_webkey()?.to_str()?).await {
            Ok(key) => key,
            Err(e) => {
                return crate::workflow::failure(
                    e.into(),
                    results.get().init_result().init_failure(),
                )
            }
        };
        let resume = input
            .has_resume()
            .then(|| crate::repository::Resume::read(input.get_resume()?))
            .transpose()?;
        let key = resume.as_ref().map(|r| r.key.clone());
        self.phase
            .set(if resume.as_ref().is_some_and(|r| r.generation > 0) {
                Phase::Recovering
            } else {
                Phase::Opening
            });
        // The session write can commit after the RPC is cancelled. Let it finish
        // and give the task result a lease whose Drop handles an abandoned reply.
        let opening = tokio::task::spawn_local(self.clone().finish_open(
            webkey,
            input.get_reveal_identity(),
            resume,
        ));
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
        if let Some(key) = key {
            out.set_resume_key(key);
            out.set_recovery_seconds(crate::shell_capnp::GRAIN_RECOVERY_SECONDS);
        }
        out.set_session(capnp_rpc::new_client(lease));
        let primary_origin = self
            .standalone
            .as_ref()
            .map(|_| self.repository.primary_origin());
        write_shared_view(&view, primary_origin.as_deref(), out.init_view());
        Ok(())
    }
}

fn write_shared_view(
    view: &View,
    standalone_primary_origin: Option<&str>,
    mut out: crate::shell_capnp::grain_view::Builder<'_>,
) {
    out.set_grain_id(&view.grain_id);
    out.set_origin(&view.origin);
    out.set_url(&view.url);
    out.set_title(&view.title);
    out.set_owner_title(&view.owner_title);
    // The canonical shared URL contains the source bearer. A standalone viewer only
    // needs the trusted primary origin to resolve navigation to another grain.
    out.set_main_href(standalone_primary_origin.unwrap_or(&view.main_href));
    out.set_icon_src(&view.icon_src);
}

struct SharedLease(Rc<SharedShell>);
impl shared_session::Server for SharedLease {
    async fn acknowledge_activity(
        self: Rc<Self>,
        _: shared_session::AcknowledgeActivityParams,
        mut results: shared_session::AcknowledgeActivityResults,
    ) -> capnp::Result<()> {
        let shell = &self.0;
        let outcome = async {
            let row = shell
                .session_row
                .get()
                .filter(|r| r.reveal_identity && shell.phase.get() == Phase::Active)
                .ok_or(Error::Unauthorized)?;
            let binding = crate::repository::ViewOfferLease::Shared {
                scope: &shell.key,
                webkey: &row.webkey,
                login_key: shell.revealed_login(true)?,
                mount: shell.mount(),
            };
            shell
                .repository
                .acknowledge_grain_activity(&row.id, binding, None)
                .await
        }
        .await;
        let result = results.get().init_result();
        match outcome {
            Ok(()) => {
                result.init_value();
                Ok(())
            }
            Err(error) => crate::workflow::failure(error.into(), result.init_failure()),
        }
    }

    async fn wait_for_view_offer(
        self: Rc<Self>,
        _: shared_session::WaitForViewOfferParams,
        mut results: shared_session::WaitForViewOfferResults,
    ) -> capnp::Result<()> {
        let shell = self.0.clone();
        drop(self); // SharedLease::drop remains able to close this wait.
        let Some(row) = shell.session_row.get() else {
            return crate::workflow::failure(
                Error::GrainUnavailable.into(),
                results.get().init_result().init_failure(),
            );
        };
        let login_key = match shell.revealed_login(row.reveal_identity) {
            Ok(key) => key,
            Err(e) => {
                return crate::workflow::failure(
                    e.into(),
                    results.get().init_result().init_failure(),
                )
            }
        };
        let binding = crate::repository::ViewOfferLease::Shared {
            scope: &shell.key,
            webkey: &row.webkey,
            login_key,
            mount: shell.mount(),
        };
        shell
            .offer_wait
            .respond(
                shell.ended.subscribe(),
                shell.repository.wait_for_view_offer(&row.id, binding),
                results.get().init_result(),
            )
            .await
    }

    async fn when_ready(
        self: Rc<Self>,
        _: shared_session::WhenReadyParams,
        mut results: shared_session::WhenReadyResults,
    ) -> capnp::Result<()> {
        let mut closed = self.0.ended.subscribe();
        let repo = self.0.repository.clone();
        let row = self.0.session_row.get().cloned();
        let key = self.0.login_key.clone();
        drop(self);
        let wait = async {
            let row = row.ok_or(Error::GrainUnavailable)?;
            row.authorize(&repo, key.as_deref()).await?;
            repo.session_response(&row.id, Some(&row.webkey_hash))
                .await?;
            row.authorize(&repo, key.as_deref()).await
        };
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
        self.0.ended.send_replace(true);
        let shell = self.0.clone();
        tokio::task::spawn_local(async move {
            shell.close().await;
        });
    }
}

#[cfg(test)]
pub(crate) async fn check_disconnect_during_open(
    repo: Arc<Repository>,
    webkey: &str,
    origin: &str,
) -> String {
    let shell = Rc::new(SharedShell::new(repo, None, None, origin.to_owned()).unwrap());
    shell.phase.set(Phase::Opening);
    let (opened, ()) = tokio::join!(biased;
        shell.clone().finish_open(webkey.to_owned(), false, None),
        shell.close(),
    );
    assert!(opened.is_err());
    let row = shell
        .session_row
        .get()
        .expect("session write should have completed");
    row.id.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_offer_standalone_main_href_exposes_only_the_primary_origin() {
        let primary = "https://shell.example.test:6080";
        let canonical = format!("{primary}/shared/source-webkey");
        let view = View {
            main_href: canonical.clone(),
            grain_id: "source".into(),
            origin: "https://ui.example.test".into(),
            url: "https://ui.example.test/_sandstorm-init?sessionid=lease".into(),
            lease: "lease".into(),
            owned: false,
            backup_warning: String::new(),
            owner_title: String::new(),
            title: "Source".into(),
            icon_src: String::new(),
            pin_icon_src: String::new(),
        };
        for (standalone, expected) in [(Some(primary), primary), (None, canonical.as_str())] {
            let mut msg = capnp::message::Builder::new_default();
            write_shared_view(&view, standalone, msg.init_root());
            let out = msg
                .get_root_as_reader::<crate::shell_capnp::grain_view::Reader>()
                .unwrap();
            assert_eq!(out.get_main_href().unwrap(), expected);
            assert_eq!(out.get_origin().unwrap(), "https://ui.example.test");
        }
    }
}
