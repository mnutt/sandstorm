use crate::{session::Session, shell_capnp::grain_session};
use serde::Deserialize;
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use tokio::sync::watch;

#[derive(Deserialize)]
pub struct View {
    #[serde(default)]
    pub owned: bool,
    #[serde(default, rename = "backupWarning")]
    pub backup_warning: String,
    #[serde(default)]
    pub lease: String,
    #[serde(rename = "grainId")]
    pub grain_id: String,
    pub origin: String,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "ownerTitle")]
    pub owner_title: String,
    #[serde(default, rename = "iconSrc")]
    pub icon_src: String,
    #[serde(default, rename = "pinIconSrc")]
    pub pin_icon_src: String,
    #[serde(default, rename = "mainHref")]
    pub main_href: String,
}

pub struct GrainScope {
    session: Session,
    key: String,
    active: RefCell<Option<String>>,
    resume_generation: std::cell::OnceCell<u32>,
    detached: Cell<bool>,
    native_grain: RefCell<Option<(String, bool)>>,
    auxiliary: tokio::sync::Mutex<Option<String>>,
    offer_wait: OfferWait,
    busy: Cell<bool>,
    ended: watch::Sender<bool>,
}
struct ExpiredLease;
struct BusyGuard<'a>(&'a Cell<bool>);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
impl GrainScope {
    pub fn new(session: Session) -> capnp::Result<Rc<Self>> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| capnp::Error::failed("Cannot create grain scope".into()))?;
        Ok(Rc::new(Self {
            session,
            key: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            active: RefCell::new(None),
            resume_generation: Default::default(),
            detached: Cell::new(false),
            native_grain: RefCell::new(None),
            auxiliary: Default::default(),
            offer_wait: Default::default(),
            busy: Cell::new(false),
            ended: watch::channel(false).0,
        }))
    }
    pub async fn open(
        self: &Rc<Self>,
        grain_id: String,
        resume: Option<crate::repository::Resume>,
    ) -> Result<(View, grain_session::Client), crate::application_error::Error> {
        if self.busy.replace(true) {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "A grain is already opening".into(),
            ));
        }
        let _opening = BusyGuard(&self.busy);
        if self.active.borrow().is_some() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Close the current grain first".into(),
            ));
        }
        // A disconnect can race the transaction committing a reclaim.
        if let Some(r) = &resume {
            let _ = self.resume_generation.set(r.generation);
        }
        let native = match &self.session.repository {
            Some(repo) => Some(
                repo.open_account_session(
                    &self.session.token,
                    &grain_id,
                    &self.session.origin,
                    resume.as_ref(),
                )
                .await?,
            ),
            None if resume.as_ref().is_some_and(|r| !r.lease.is_empty()) => {
                return Err(crate::repository::Error::GrainUnavailable.into())
            }
            None => None,
        };
        let view = if let Some(view) = native {
            if *self.ended.borrow() {
                if !self.detached.get() {
                    self.session
                        .repository
                        .as_ref()
                        .unwrap()
                        .release_account_session(&view.lease, self.resume_generation.get().copied())
                        .await?;
                }
                return Err((axum::http::StatusCode::GONE, "Grain session closed".into()));
            }
            self.native_grain.replace(Some((grain_id, view.owned)));
            view
        } else {
            let value = self
                .session
                .call("openGrain", json!({"scope": self.key, "grainId": grain_id}))
                .await?;
            match serde_json::from_value(value) {
                Ok(view) => view,
                Err(_) => {
                    self.close_all().await;
                    return Err((
                        axum::http::StatusCode::BAD_GATEWAY,
                        "Invalid grain session".into(),
                    ));
                }
            }
        };
        *self.active.borrow_mut() = Some(view.lease.clone());
        let client = capnp_rpc::new_client(Lease {
            scope: self.clone(),
            lease: view.lease.clone(),
            grain_id: view.grain_id.clone(),
            closed: Cell::new(false),
            powerbox_slot: Default::default(),
            renaming: Cell::new(false),
            rendering: Default::default(),
        });
        Ok((view, client))
    }
    async fn close(self: &Rc<Self>, lease: &str) -> capnp::Result<()> {
        if self.active.borrow().as_deref() == Some(lease) {
            *self.active.borrow_mut() = None;
            self.ended.send_replace(true);
        }
        if self.native_grain.borrow().is_some() {
            // Disconnect can cancel either the close RPC or the renewal loop.
            // Finish releasing the durable lease even after its caller goes away.
            let scope = self.clone();
            let lease = lease.to_owned();
            return tokio::task::spawn_local(async move {
                let repo = scope.session.repository.as_ref().unwrap();
                if !scope.detached.get() {
                    repo.release_account_session(&lease, scope.resume_generation.get().copied())
                        .await
                        .map_err(|e| capnp::Error::failed(e.to_string()))?;
                }
                if scope.auxiliary.lock().await.take().is_some() {
                    scope
                        .session
                        .call("closeGrain", json!({"scope":scope.key}))
                        .await
                        .map_err(|(_, error)| capnp::Error::failed(error))?;
                }
                Ok(())
            })
            .await
            .map_err(|_| capnp::Error::failed("Grain close stopped".into()))?;
        }
        self.session
            .call("closeGrain", json!({ "scope": self.key, "lease": lease }))
            .await
            .map_err(|(_, error)| capnp::Error::failed(error))?;
        Ok(())
    }
    pub async fn close_all(self: &Rc<Self>) {
        self.ended.send_replace(true);
        let active = self.active.borrow().clone();
        if self.session.repository.is_some() {
            if let Some(id) = active {
                let _ = self.close(&id).await;
            }
            return;
        }
        // Also closes a creation still in flight in Meteor after RPC cancellation.
        let _ = self
            .session
            .call("closeGrain", json!({ "scope": self.key }))
            .await;
        *self.active.borrow_mut() = None;
    }
    async fn keep(
        &self,
        lease: &str,
        keep_alive: &mut crate::backend::GrainKeepAlive,
        storage: Option<&Rc<crate::storage_usage::StorageUsage>>,
    ) -> bool {
        let native_grain = self.native_grain.borrow().clone();
        if let Some((grain, owned)) = native_grain {
            let repo = self.session.repository.as_ref().unwrap();
            let renewed = repo
                .renew_account_session(
                    &self.session.token,
                    lease,
                    &grain,
                    owned,
                    self.resume_generation.get().copied(),
                )
                .await;
            let Ok(owner) = renewed else { return false };
            if let Some(backend) = &self.session.backend {
                keep_alive.refresh(backend, &grain).await;
            }
            if let (Some(storage), Some(owner)) = (storage, owner) {
                storage.refresh(owner);
            }
            if let Some(aux) = self.auxiliary.lock().await.as_ref() {
                let _ = self
                    .session
                    .call("keepGrain", json!({"scope":self.key,"lease":aux}))
                    .await;
            }
            true
        } else {
            self.session
                .call("keepGrain", json!({"scope":self.key,"lease":lease}))
                .await
                .is_ok()
        }
    }

    async fn maintain(
        self: &Rc<Self>,
        storage: Option<&Rc<crate::storage_usage::StorageUsage>>,
        interval: Duration,
    ) -> Result<(), ExpiredLease> {
        let Some(lease) = self.active.borrow().clone() else {
            return Ok(());
        };
        let mut ended = self.ended.subscribe();
        let mut keep_alive = crate::backend::GrainKeepAlive::default();
        tokio::select! {
            biased;
            _ = ended.wait_for(|closed| *closed) => return Ok(()),
            result = async {
                loop {
                    tokio::time::sleep(interval).await;
                    if !self.keep(&lease, &mut keep_alive, storage).await { break; }
                }
                if let (Some(repo), Some(generation)) = (&self.session.repository, self.resume_generation.get()) {
                    if repo.expired_recoverable_view(&lease, *generation).await {
                        return Err(ExpiredLease);
                    }
                }
                Ok(())
            } => result?,
        }
        let _ = self.close(&lease).await;
        Ok(())
    }
}
pub(crate) struct Lease {
    pub(crate) powerbox_slot: crate::powerbox::RequestSlot,
    grain_id: String,
    scope: Rc<GrainScope>,
    lease: String,
    closed: Cell<bool>,
    renaming: Cell<bool>,
    rendering: std::sync::Arc<tokio::sync::Mutex<()>>,
}
impl Lease {
    pub(crate) fn session(&self) -> &Session {
        &self.scope.session
    }

    pub(crate) async fn create_share(
        &self,
        label: &str,
        role: &str,
    ) -> Result<String, crate::application_error::Error> {
        if self.scope.session.repository.is_none() {
            let value = self
                .bridge_call("createShare", json!({"label":label,"role":role}))
                .await?;
            return value["token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    (
                        axum::http::StatusCode::BAD_GATEWAY,
                        "Invalid sharing response".into(),
                    )
                });
        }
        if self.closed.get() || *self.scope.ended.borrow() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Grain session closed".into(),
            ));
        }
        Ok(self
            .scope
            .session
            .repository
            .as_ref()
            .unwrap()
            .create_share(&self.scope.session.token, &self.lease, label, role)
            .await?)
    }

    pub(crate) async fn update_share(
        &self,
        id: &str,
        change: crate::repository::GrantChange<'_>,
    ) -> Result<(), crate::application_error::Error> {
        use crate::repository::GrantChange;
        if self.closed.get() || *self.scope.ended.borrow() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Grain session closed".into(),
            ));
        }
        if let Some(repo) = &self.scope.session.repository {
            return Ok(repo
                .update_share(&self.scope.session.token, &self.lease, id, change)
                .await?);
        }
        let changes = match change {
            GrantChange::Edit { label, role } => {
                let mut fields = json!({});
                if let Some((expected, value)) = label {
                    fields["label"] = json!(value);
                    fields["expectedLabel"] = json!(expected);
                }
                if let Some((expected, value)) = role {
                    fields["role"] = json!(value);
                    fields["expectedRole"] = json!(expected);
                }
                fields
            }
            GrantChange::Revoke => json!({"revoked":true}),
        };
        self.bridge_call("updateShare", json!({"id":id, "changes":changes}))
            .await?;
        Ok(())
    }

    pub(crate) async fn sharing_state(
        &self,
    ) -> Result<serde_json::Value, crate::application_error::Error> {
        if self.scope.session.repository.is_none() {
            return self.bridge_call("getSharing", json!({})).await;
        }
        let closed = || self.closed.get() || *self.scope.ended.borrow();
        if closed() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Grain session closed".into(),
            ));
        }
        let state = self
            .scope
            .session
            .repository
            .as_ref()
            .unwrap()
            .sharing_state(&self.scope.session.token, &self.lease)
            .await?;
        if closed() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Grain session closed".into(),
            ));
        }
        Ok(state)
    }

    pub(crate) async fn bridge_call(
        &self,
        operation: &str,
        mut input: serde_json::Value,
    ) -> Result<serde_json::Value, crate::application_error::Error> {
        if self.closed.get() || *self.scope.ended.borrow() {
            return Err((
                axum::http::StatusCode::CONFLICT,
                "Grain session closed".into(),
            ));
        }
        input["scope"] = json!(self.scope.key);
        let lease = if self.scope.native_grain.borrow().is_some() {
            let mut auxiliary = self.scope.auxiliary.lock().await;
            if *self.scope.ended.borrow() {
                return Err((axum::http::StatusCode::GONE, "Grain session closed".into()));
            }
            if auxiliary.is_none() {
                let value = self
                    .scope
                    .session
                    .call(
                        "openGrain",
                        json!({"scope":self.scope.key,
                    "grainId":self.grain_id,"accountSession":self.lease}),
                    )
                    .await?;
                *auxiliary = Some(
                    serde_json::from_value::<View>(value)
                        .map_err(|_| {
                            (
                                axum::http::StatusCode::BAD_GATEWAY,
                                "Invalid grain lease".into(),
                            )
                        })?
                        .lease,
                );
            }
            auxiliary.as_ref().unwrap().clone()
        } else {
            self.lease.clone()
        };
        input["lease"] = json!(lease);
        self.scope.session.call(operation, input).await
    }
}
/// At most one consumer per lease. Dropping the RPC future drops both the repository
/// wait and its guard, so a cancelled call cannot consume a later notification.
#[derive(Default)]
pub(crate) struct OfferWait(Cell<bool>);

impl OfferWait {
    async fn receive(
        &self,
        mut ended: watch::Receiver<bool>,
        wait: impl std::future::Future<
            Output = Result<crate::repository::ViewOffer, crate::repository::Error>,
        >,
    ) -> Result<crate::repository::ViewOffer, crate::application_error::Error> {
        use axum::http::StatusCode;
        if self.0.replace(true) {
            return Err((
                StatusCode::CONFLICT,
                "Already waiting for a view offer.".into(),
            ));
        }
        let _waiting = BusyGuard(&self.0);
        tokio::select! {
            biased;
            _ = ended.wait_for(|closed| *closed) => Err((StatusCode::GONE, "Grain session closed.".into())),
            offer = wait => Ok(offer?),
        }
    }

    pub(crate) async fn respond(
        &self,
        ended: watch::Receiver<bool>,
        wait: impl std::future::Future<
            Output = Result<crate::repository::ViewOffer, crate::repository::Error>,
        >,
        result: crate::shell_capnp::result::Builder<'_, crate::shell_capnp::view_offer::Owned>,
    ) -> capnp::Result<()> {
        use crate::repository::ViewOffer;
        match self.receive(ended, wait).await {
            Ok(ViewOffer::Grain(id)) => result.init_value().set_grain_id(id),
            Ok(ViewOffer::Shared(token)) => result.init_value().set_shared_token(token),
            Ok(ViewOffer::Link(link)) => result.init_value().set_capability_link(link),
            Err(error) => return crate::workflow::failure(error, result.init_failure()),
        }
        Ok(())
    }
}

impl grain_session::Server for Lease {
    async fn wait_for_view_offer(
        self: Rc<Self>,
        _: grain_session::WaitForViewOfferParams,
        mut results: grain_session::WaitForViewOfferResults,
    ) -> capnp::Result<()> {
        let scope = self.scope.clone();
        let lease = self.lease.clone();
        drop(self); // The pending call must not keep the exported lease alive.
        let repo = scope.session.repository.as_ref().ok_or_else(|| {
            capnp::Error::unimplemented("View offers require native session storage.".into())
        })?;
        let binding = crate::repository::ViewOfferLease::Account {
            login: &scope.session.token,
        };
        scope
            .offer_wait
            .respond(
                scope.ended.subscribe(),
                repo.wait_for_view_offer(&lease, binding),
                results.get().init_result(),
            )
            .await
    }

    async fn sharing(
        self: Rc<Self>,
        _: grain_session::SharingParams,
        mut results: grain_session::SharingResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_sharing(capnp_rpc::new_client(crate::sharing::Sharing(self)));
        Ok(())
    }

    async fn when_ready(
        self: Rc<Self>,
        _: grain_session::WhenReadyParams,
        mut results: grain_session::WhenReadyResults,
    ) -> capnp::Result<()> {
        if self.scope.native_grain.borrow().is_some() {
            let repo = self.scope.session.repository.clone().unwrap();
            let id = self.lease.clone();
            let mut ended = self.scope.ended.subscribe();
            drop(self);
            let result = tokio::select! {
                biased;
                _ = ended.wait_for(|closed|*closed) => Err(crate::repository::Error::GrainUnavailable),
                result = repo.session_response(&id, None) => result,
            };
            return match result {
                Ok(()) => {
                    results.get().init_result().init_value();
                    Ok(())
                }
                Err(e) => {
                    crate::workflow::failure(e.into(), results.get().init_result().init_failure())
                }
            };
        }
        let bridge = match self.scope.session.main_shell() {
            Ok(bridge) => bridge.clone(),
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let input =
            json!({"token":self.scope.session.token,"scope":self.scope.key,"lease":self.lease});
        let ended = self.scope.ended.subscribe();
        drop(self);
        match crate::readiness::wait(&bridge, "waitGrainResponse", input, ended).await {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }

    async fn when_closed(
        self: Rc<Self>,
        _: grain_session::WhenClosedParams,
        _: grain_session::WhenClosedResults,
    ) -> capnp::Result<()> {
        let mut ended = self.scope.ended.subscribe();
        drop(self);
        ended
            .wait_for(|closed| *closed)
            .await
            .map_err(|_| capnp::Error::disconnected("Grain session ended".into()))?;
        Ok(())
    }

    async fn begin_powerbox(
        self: Rc<Self>,
        params: grain_session::BeginPowerboxParams,
        mut results: grain_session::BeginPowerboxResults,
    ) -> capnp::Result<()> {
        let query = crate::powerbox::query(params.get()?.get_query()?)?;
        match crate::powerbox::Request::open(
            self.clone(),
            None,
            vec![self.lease.clone()],
            tokio::time::Instant::now() + Duration::from_secs(300),
            query,
        )
        .await
        {
            Ok((request, value)) => {
                value.write(results.get().init_result().init_value())?;
                results.get().set_request(capnp_rpc::new_client(request));
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())?
            }
        }
        Ok(())
    }

    async fn rename(
        self: Rc<Self>,
        params: grain_session::RenameParams,
        mut results: grain_session::RenameResults,
    ) -> capnp::Result<()> {
        let title = params.get()?.get_title()?.to_str()?;
        if self.renaming.replace(true) {
            return crate::workflow::failure(
                (
                    axum::http::StatusCode::CONFLICT,
                    "A rename is already in progress.".into(),
                ),
                results.get().init_result().init_failure(),
            );
        }
        let _renaming = BusyGuard(&self.renaming);
        let outcome = async {
            if self.closed.get() || *self.scope.ended.borrow() {
                return Err((axum::http::StatusCode::GONE, "Grain session closed.".into()));
            }
            if let Some(repo) = &self.scope.session.repository {
                Ok(repo
                    .rename_grain(&self.scope.session.token, &self.grain_id, title)
                    .await?)
            } else {
                let value = self
                    .bridge_call("renameGrain", json!({"title":title}))
                    .await?;
                serde_json::from_value::<crate::read_model::GrainTitles>(value).map_err(|_| {
                    (
                        axum::http::StatusCode::BAD_GATEWAY,
                        "Invalid grain title response.".into(),
                    )
                })
            }
        }
        .await;
        match outcome {
            Ok(value) => {
                let mut out = results.get().init_result().init_value();
                out.set_title(value.title);
                out.set_owner_title(value.owner_title);
            }
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
        Ok(())
    }

    async fn render_template(
        self: Rc<Self>,
        params: grain_session::RenderTemplateParams,
        mut results: grain_session::RenderTemplateResults,
    ) -> capnp::Result<()> {
        let options = crate::template::options(params.get()?.get_options()?)?;
        if self.scope.session.bridge.is_none() {
            if let Some(repo) = &self.scope.session.repository {
                let failure =
                    |message: &str| (axum::http::StatusCode::CONFLICT, message.to_owned());
                let result = results.get().init_result();
                if self.closed.get() || *self.scope.ended.borrow() {
                    return crate::workflow::failure(
                        failure("Grain session closed"),
                        result.init_failure(),
                    );
                }
                let Ok(rendering) = self.rendering.clone().try_lock_owned() else {
                    return crate::workflow::failure(
                        failure("A template request is already pending"),
                        result.init_failure(),
                    );
                };
                let pending = crate::template::issue(
                    repo.clone(),
                    self.scope.session.token.clone(),
                    self.lease.clone(),
                    options,
                    rendering,
                )
                .await;
                let offer = match pending {
                    Ok(offer) => offer,
                    Err(error) => {
                        return crate::workflow::failure(error.into(), result.init_failure())
                    }
                };
                if self.closed.get() || *self.scope.ended.borrow() {
                    return crate::workflow::failure(
                        failure("Grain session closed"),
                        result.init_failure(),
                    );
                }
                let mut out = result.init_value();
                out.set_token(offer.token);
                out.set_host(offer.host);
                let _ = offer.delivered.send(());
                return Ok(());
            }
        }
        let value = match self
            .bridge_call("renderTemplate", json!({"options": options}))
            .await
        {
            Ok(value) => value,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let token = value["token"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| capnp::Error::failed("Invalid template token".into()))?;
        let host = value["host"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| capnp::Error::failed("Invalid template host".into()))?;
        let mut out = results.get().init_result().init_value();
        out.set_token(token);
        out.set_host(host);
        Ok(())
    }

    async fn close(
        self: Rc<Self>,
        _: grain_session::CloseParams,
        _: grain_session::CloseResults,
    ) -> capnp::Result<()> {
        if !self.closed.replace(true) {
            // Mark before awaiting: repeated close calls must not amplify bridge IO.
            self.scope.close(&self.lease).await?;
        }
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if !self.closed.replace(true) {
            self.scope.ended.send_replace(true);
            let scope = self.scope.clone();
            let lease = self.lease.clone();
            tokio::task::spawn_local(async move {
                let _ = scope.close(&lease).await;
            });
        }
    }
}

// One independently authorized scope per open grain. The browser connection
// owns the group, including pending opens, so disconnect can stop renewals and release unfinished opens.
pub struct Scope {
    session: Session,
    grains: RefCell<Vec<Rc<GrainScope>>>,
    opened: futures::channel::mpsc::UnboundedSender<Rc<GrainScope>>,
    renewals: RefCell<Option<futures::channel::mpsc::UnboundedReceiver<Rc<GrainScope>>>>,
}
impl Scope {
    pub fn new(session: Session) -> capnp::Result<Rc<Self>> {
        let (opened, renewals) = futures::channel::mpsc::unbounded();
        Ok(Rc::new(Self {
            session,
            opened,
            renewals: RefCell::new(Some(renewals)),
            grains: RefCell::new(Vec::new()),
        }))
    }
    pub async fn open(
        self: &Rc<Self>,
        grain_id: String,
        resume: Option<crate::repository::Resume>,
    ) -> Result<(View, grain_session::Client), crate::application_error::Error> {
        let grain = GrainScope::new(self.session.clone()).map_err(|_| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Could not create grain scope".into(),
            )
        })?;
        {
            let mut grains = self.grains.borrow_mut();
            grains.retain(|grain| !*grain.ended.borrow());
            grains.push(grain.clone());
        }
        // A cancelled RPC can still commit the Mongo write. Let open finish
        // so close_all or the returned lease can release the gateway row.
        let opened = self.opened.clone();
        tokio::task::spawn_local(async move {
            let result = grain.open(grain_id, resume).await;
            if result.is_ok() {
                let _ = opened.unbounded_send(grain);
            } else {
                grain.ended.send_replace(true);
            }
            result
        })
        .await
        .map_err(|_| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Grain open stopped".into(),
            )
        })?
    }
    pub fn supports_resume(&self) -> bool {
        self.session.repository.is_some()
    }
    pub fn detach(&self) {
        for grain in self.grains.borrow().iter() {
            if grain
                .resume_generation
                .get()
                .is_some_and(|&generation| generation > 0 || grain.active.borrow().is_some())
                && !*grain.ended.borrow()
            {
                grain.detached.set(true);
            }
        }
    }
    pub async fn close_all(&self) {
        let grains = std::mem::take(&mut *self.grains.borrow_mut());
        for grain in grains {
            grain.close_all().await;
        }
    }
    pub async fn maintain(&self, storage: Option<&Rc<crate::storage_usage::StorageUsage>>) {
        self.maintain_at(storage, Duration::from_secs(10)).await;
    }

    async fn maintain_at(
        &self,
        storage: Option<&Rc<crate::storage_usage::StorageUsage>>,
        interval: Duration,
    ) {
        use futures::{StreamExt, TryStreamExt};
        let renewals = self
            .renewals
            .borrow_mut()
            .take()
            .expect("one maintenance task per connection");
        // Ending maintenance closes the socket. Detach all its live tabs
        // first, just as for a transport disconnect.
        if renewals
            .map(Ok)
            .try_for_each_concurrent(None, |grain| async move {
                grain.maintain(storage, interval).await
            })
            .await
            .is_err()
        {
            self.detach();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn view_offer_wait_cancels_on_close_or_call_drop() {
        use crate::repository::ViewOffer;
        use axum::http::StatusCode;
        use std::future::{pending, ready};

        let slot = OfferWait::default();
        let (ended, rx) = watch::channel(false);
        let mut first = Box::pin(slot.receive(rx.clone(), pending()));
        assert!(futures::poll!(&mut first).is_pending());
        assert_eq!(
            slot.receive(rx.clone(), pending()).await.unwrap_err().0,
            StatusCode::CONFLICT
        );

        // Cancelling the pending RPC leaves the same live lease available for another call.
        drop(first);
        let mut second = Box::pin(slot.receive(rx.clone(), pending()));
        assert!(futures::poll!(&mut second).is_pending());
        ended.send_replace(true);
        assert_eq!(second.await.unwrap_err().0, StatusCode::GONE);
        // An already-ready offer must not win a race with closure.
        assert_eq!(
            slot.receive(rx, ready(Ok(ViewOffer::Grain("target".into()))))
                .await
                .unwrap_err()
                .0,
            StatusCode::GONE
        );
    }

    #[tokio::test]
    async fn view_offer_results_distinguish_grain_ids_and_shared_bearers() {
        use crate::{
            repository::ViewOffer,
            shell_capnp::{result, view_offer},
        };
        use std::future::ready;

        let (_open, rx) = watch::channel(false);
        let slot = OfferWait::default();
        for offer in [
            ViewOffer::Grain("grain".into()),
            ViewOffer::Shared("accepted".into()),
            ViewOffer::Link("https://api.test/#example".into()),
        ] {
            let mut msg = capnp::message::Builder::new_default();
            slot.respond(rx.clone(), ready(Ok(offer)), msg.init_root())
                .await
                .unwrap();
            let out = msg
                .get_root_as_reader::<result::Reader<view_offer::Owned>>()
                .unwrap();
            let result::Value(value) = out.which().unwrap() else {
                panic!("missing view offer")
            };
            match value.unwrap().which().unwrap() {
                view_offer::GrainId(s) => assert_eq!(s.unwrap().to_str().unwrap(), "grain"),
                view_offer::SharedToken(s) => assert_eq!(s.unwrap().to_str().unwrap(), "accepted"),
                view_offer::CapabilityLink(s) => {
                    assert_eq!(s.unwrap().to_str().unwrap(), "https://api.test/#example")
                }
            }
        }
    }

    fn test_scope(path: std::path::PathBuf) -> Rc<GrainScope> {
        GrainScope::new(Session {
            github: crate::oauth::Service::new("https://main.test", crate::oauth::Provider::Github),
            google: crate::oauth::Service::new("https://main.test", crate::oauth::Provider::Google),
            oidc: crate::oauth::Service::new("https://main.test", crate::oauth::Provider::Oidc),
            origin: "https://example.test".into(),
            file_jobs: Default::default(),
            backend: None,
            repository: None,
            bridge: Some(crate::bridge::Bridge::new(path).unwrap()),
            token: "token".into(),
        })
        .unwrap()
    }

    pub(crate) async fn cancel_native_close(
        repo: std::sync::Arc<crate::repository::Repository>,
        lease: &str,
    ) {
        let mut session = test_scope("/unused".into()).session.clone();
        session.repository = Some(repo);
        let scope = GrainScope::new(session).unwrap();
        scope.native_grain.replace(Some(("grain".into(), true)));
        scope.active.replace(Some(lease.to_owned()));
        let mut close = Box::pin(scope.close(lease));
        assert!(futures::poll!(&mut close).is_pending());
        assert!(*scope.ended.borrow());
        drop(close);
    }

    #[tokio::test]
    async fn stalled_renewal_leaves_sibling_running_and_cancels_on_close() {
        use axum::{routing::post, Json, Router};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renew.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (calls, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/keepGrain",
            post(move |Json(input): Json<serde_json::Value>| {
                let calls = calls.clone();
                async move {
                    let stalled = input["lease"] == "slow";
                    calls.send(stalled).unwrap();
                    if stalled {
                        std::future::pending::<()>().await;
                    }
                    Json(json!({}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let slow = test_scope(path.clone());
        let fast = test_scope(path);
        slow.active.replace(Some("slow".into()));
        fast.active.replace(Some("fast".into()));
        let scope = Scope::new(fast.session.clone()).unwrap();
        scope.opened.unbounded_send(slow.clone()).unwrap();
        scope.opened.unbounded_send(fast.clone()).unwrap();
        let maintain = scope.maintain_at(None, Duration::from_millis(5));
        let check = async {
            let mut slow_started = false;
            let mut healthy = 0;
            while !slow_started || healthy < 6 {
                if seen.recv().await.unwrap() {
                    slow_started = true;
                } else {
                    healthy += 1;
                }
            }
            slow.ended.send_replace(true);
            // Cancellation drops the pending renewal without waiting for the bridge.
            while Rc::strong_count(&slow) != 1 {
                tokio::task::yield_now().await;
            }
            assert!(!seen.recv().await.unwrap());
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::select! { _ = maintain => panic!("maintenance ended"), _ = check => {} }
        })
        .await
        .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn failed_powerbox_cancel_can_be_retried() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        tokio::task::LocalSet::new()
            .run_until(async {
                let path = std::env::temp_dir()
                    .join(format!("rust-powerbox-close-{}.sock", std::process::id()));
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                let attempts = Arc::new(AtomicUsize::new(0));
                let app = Router::new()
                    .route(
                        "/powerbox",
                        post({
                            let attempts = attempts.clone();
                            move |Json(input): Json<serde_json::Value>| {
                                let attempts = attempts.clone();
                                async move {
                                    if input["operation"] == "begin" {
                                        return (
                                            StatusCode::OK,
                                            Json(json!({"status":"choices","candidates":[]})),
                                        );
                                    }
                                    assert_eq!(input["operation"], "cancel");
                                    let status = if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                                        StatusCode::SERVICE_UNAVAILABLE
                                    } else {
                                        StatusCode::OK
                                    };
                                    (status, Json(json!({})))
                                }
                            }
                        }),
                    )
                    .route("/closeGrain", post(|| async { Json(json!({})) }));
                let server = tokio::spawn(async move {
                    axum::serve(listener, app).await.unwrap();
                });
                let scope = test_scope(path.clone());
                *scope.active.borrow_mut() = Some("lease".into());
                let grain: grain_session::Client = capnp_rpc::new_client(Lease {
                    grain_id: "grain".into(),
                    scope,
                    lease: "lease".into(),
                    closed: Cell::new(false),
                    powerbox_slot: Default::default(),
                    renaming: Cell::new(false),
                    rendering: Default::default(),
                });
                let response = grain.begin_powerbox_request().send().promise.await.unwrap();
                let request = response.get().unwrap().get_request().unwrap();
                assert!(request.cancel_request().send().promise.await.is_err());
                let (first, second) = tokio::join!(
                    request.cancel_request().send().promise,
                    request.cancel_request().send().promise
                );
                first.unwrap();
                second.unwrap();
                assert_eq!(attempts.load(Ordering::SeqCst), 2);
                server.abort();
                std::fs::remove_file(path).unwrap();
            })
            .await;
    }

    #[tokio::test]
    async fn pending_readiness_does_not_retain_grain_lease() {
        tokio::task::LocalSet::new()
            .run_until(async {
                use axum::{routing::post, Json, Router};
                let path = std::env::temp_dir()
                    .join(format!("rust-grain-ready-{}.sock", std::process::id()));
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                let entered = std::sync::Arc::new(tokio::sync::Notify::new());
                let notify = entered.clone();
                let app = Router::new()
                    .route(
                        "/waitGrainResponse",
                        post(move || {
                            let notify = notify.clone();
                            async move {
                                notify.notify_one();
                                std::future::pending::<Json<serde_json::Value>>().await
                            }
                        }),
                    )
                    .route("/closeGrain", post(|| async { Json(json!({})) }));
                let server = tokio::spawn(async move {
                    axum::serve(listener, app).await.unwrap();
                });
                let scope = test_scope(path.clone());
                *scope.active.borrow_mut() = Some("lease".into());
                let client: grain_session::Client = capnp_rpc::new_client(Lease {
                    grain_id: "grain".into(),
                    scope: scope.clone(),
                    lease: "lease".into(),
                    closed: Cell::new(false),
                    powerbox_slot: Default::default(),
                    renaming: Cell::new(false),
                    rendering: Default::default(),
                });
                let ready = tokio::task::spawn_local(client.when_ready_request().send().promise);
                tokio::time::timeout(Duration::from_secs(1), entered.notified())
                    .await
                    .unwrap();
                drop(client);
                let response = tokio::time::timeout(Duration::from_secs(1), ready)
                    .await
                    .expect("readiness must not retain the lease")
                    .unwrap()
                    .unwrap();
                assert!(response.get().unwrap().get_result().unwrap().has_failure());
                assert!(*scope.ended.borrow());
                server.abort();
                let _ = std::fs::remove_file(path);
            })
            .await;
    }

    #[tokio::test]
    async fn pending_lifetime_call_does_not_retain_grain_lease() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let scope = GrainScope::new(Session {
                    github: crate::oauth::Service::new(
                        "https://main.test",
                        crate::oauth::Provider::Github,
                    ),
                    google: crate::oauth::Service::new(
                        "https://main.test",
                        crate::oauth::Provider::Google,
                    ),
                    oidc: crate::oauth::Service::new(
                        "https://main.test",
                        crate::oauth::Provider::Oidc,
                    ),
                    origin: "https://example.test".into(),
                    file_jobs: Default::default(),
                    backend: None,
                    repository: None,
                    bridge: Some(
                        crate::bridge::Bridge::new("/dev/null/grain-test.sock".into()).unwrap(),
                    ),
                    token: "test".into(),
                })
                .unwrap();
                *scope.active.borrow_mut() = Some("lease".into());
                let client: grain_session::Client = capnp_rpc::new_client(Lease {
                    grain_id: "grain".into(),
                    scope: scope.clone(),
                    lease: "lease".into(),
                    closed: Cell::new(false),
                    powerbox_slot: Default::default(),
                    renaming: Cell::new(false),
                    rendering: Default::default(),
                });
                let terminal =
                    tokio::task::spawn_local(client.when_closed_request().send().promise);
                tokio::task::yield_now().await;
                drop(client);
                tokio::time::timeout(Duration::from_secs(1), terminal)
                    .await
                    .expect("releasing the capability must end the grain lease")
                    .unwrap()
                    .unwrap();
                assert!(*scope.ended.borrow());
                assert!(scope.active.borrow().is_none());
            })
            .await;
    }
}
