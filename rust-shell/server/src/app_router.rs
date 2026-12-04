//! The private gateway opens account and shared-link web sessions over the canonical app RPC
//! interfaces. The browser only receives an iframe URL and a shell lease.
mod domains;
use crate::{
    backend::Backend,
    repository::Repository,
    sandstorm_capnp::{
        backend_capnp::gateway_router,
        supervisor_capnp::{supervisor, system_persistent},
        util_capnp::handle,
        web_session_capnp::web_session,
    },
};
use capnp::traits::HasTypeId;
pub(crate) use domains::{ForeignHost, PublishingDns};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

pub struct Router {
    pub repo: Arc<Repository>,
    pub backend: Backend,
    pub legacy: gateway_router::Client,
    pub dns: PublishingDns,
}

// The gateway caches this capability. Dropping the last reference also closes
// its dedicated backend connection. Only public-file reads are forwarded.
struct StaticPublisher {
    repo: Arc<Repository>,
    public_id: String,
    launch: crate::repository::GrainStart,
    supervisor: supervisor::Client,
    _live: tokio::sync::oneshot::Sender<()>,
}

impl supervisor::Server for StaticPublisher {
    async fn get_www_file_hack(
        self: Rc<Self>,
        params: supervisor::GetWwwFileHackParams,
        mut results: supervisor::GetWwwFileHackResults,
    ) -> capnp::Result<()> {
        if !self
            .repo
            .publisher_current(&self.public_id, &self.launch)
            .await
            .map_err(public_error)?
        {
            return Err(capnp::Error::disconnected("Publication changed".into()));
        }
        let params = params.get()?;
        let mut read = self.supervisor.get_www_file_hack_request();
        read.get().set_path(params.get_path()?);
        read.get().set_metadata_only(params.get_metadata_only());
        read.get().set_stream(params.get_stream()?);
        let status = read.send().promise.await?.get()?.get_status()?;
        results.get().set_status(status);
        Ok(())
    }
}

struct FirstResponse {
    repo: Arc<Repository>,
    id: String,
    attempt: String,
    outcome: Result<(), crate::repository::Error>,
}
impl handle::Server for FirstResponse {}
impl Drop for FirstResponse {
    fn drop(&mut self) {
        let repo = self.repo.clone();
        let id = self.id.clone();
        let attempt = self.attempt.clone();
        let outcome = self.outcome.clone();
        tokio::task::spawn_local(async move {
            if let Err(error) = repo.finish_browser_open(&id, &attempt, outcome).await {
                eprintln!("Rust shell browser readiness: {error}");
            }
        });
    }
}

#[derive(Default)]
pub(crate) struct Observer {
    handles: RefCell<Vec<handle::Client>>,
    // Releasing the WebSession releases its observer and the backend RPC driver.
    live: Cell<Option<tokio::sync::oneshot::Sender<()>>>,
    revoked: Cell<bool>,
}
impl Observer {
    pub(crate) fn until_released() -> (
        system_persistent::revocation_observer::Client,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let (live, released) = tokio::sync::oneshot::channel();
        (
            capnp_rpc::new_client(Self {
                handles: Default::default(),
                live: Cell::new(Some(live)),
                revoked: Cell::new(false),
            }),
            released,
        )
    }
    fn revoke(&self) {
        self.revoked.set(true);
        self.handles.borrow_mut().clear();
        self.live.take();
    }
    pub(crate) fn for_claim(
        revoked: impl std::future::Future<Output = ()> + 'static,
    ) -> (
        system_persistent::revocation_observer::Client,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let (live, released) = tokio::sync::oneshot::channel();
        let observer = Rc::new(Self {
            live: Cell::new(Some(live)),
            ..Default::default()
        });
        let weak = Rc::downgrade(&observer);
        let (lost, loss) = tokio::sync::oneshot::channel();
        tokio::task::spawn_local(async move {
            tokio::select! {
                _ = released => {},
                _ = revoked => {
                    if let Some(observer) = weak.upgrade() {
                        observer.revoke();
                    }
                    let _ = lost.send(());
                }
            }
        });
        (capnp_rpc::new_client_from_rc(observer), loss)
    }
}
impl system_persistent::revocation_observer::Server for Observer {
    async fn drop_when_revoked(
        self: Rc<Self>,
        p: system_persistent::revocation_observer::DropWhenRevokedParams,
        _: system_persistent::revocation_observer::DropWhenRevokedResults,
    ) -> capnp::Result<()> {
        if !self.revoked.get() {
            self.handles.borrow_mut().push(p.get()?.get_handle()?);
        }
        Ok(())
    }
}
impl gateway_router::Server for Router {
    async fn route_foreign_hostname(
        self: Rc<Self>,
        params: gateway_router::RouteForeignHostnameParams,
        mut results: gateway_router::RouteForeignHostnameResults,
    ) -> capnp::Result<()> {
        let raw = params.get()?.get_hostname()?.to_str()?;
        let mut info = results.get().init_info();
        let Some(host) = ForeignHost::parse(raw) else {
            info.set_unknown(());
            return Ok(());
        };
        if self
            .repo
            .is_standalone_domain(&host.hostname)
            .await
            .map_err(public_error)?
        {
            info.set_standalone(());
        } else if let Some(id) = self.dns.public_id(&host).await? {
            info.set_static_publishing(id);
        } else {
            info.set_unknown(());
            return Ok(());
        }
        info.set_ttl_seconds(30);
        Ok(())
    }

    async fn get_static_publishing_host(
        self: Rc<Self>,
        params: gateway_router::GetStaticPublishingHostParams,
        mut results: gateway_router::GetStaticPublishingHostResults,
    ) -> capnp::Result<()> {
        let public_id = params.get()?.get_public_id()?.to_str()?;
        let launch = match self.repo.published_grain(public_id).await {
            Ok(launch) => launch,
            Err(crate::repository::Error::GrainUnavailable) => return Ok(()),
            Err(error) => return Err(public_error(error)),
        };
        let connection = self.backend.connect().await.map_err(public_error)?;
        let (live, released) = tokio::sync::oneshot::channel();
        let backend = connection.bind_session(async move {
            let _ = released.await;
        });
        let supervisor = backend.supervisor(&launch)?;
        supervisor.keep_alive_request().send().promise.await?;
        results
            .get()
            .set_supervisor(capnp_rpc::new_client(StaticPublisher {
                repo: self.repo.clone(),
                public_id: public_id.to_owned(),
                launch,
                supervisor,
                _live: live,
            }));
        Ok(())
    }

    async fn keepalive_api_token(
        self: Rc<Self>,
        params: gateway_router::KeepaliveApiTokenParams,
        mut results: gateway_router::KeepaliveApiTokenResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let valid = self
            .repo
            .keepalive_api_token(p.get_api_token()?.to_str()?, p.get_duration_ms())
            .await
            .map_err(public_error)?;
        results.get().set_valid(valid);
        Ok(())
    }

    async fn get_api_host_resource(
        self: Rc<Self>,
        params: gateway_router::GetApiHostResourceParams,
        mut results: gateway_router::GetApiHostResourceResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        if let Some(resource) = self
            .repo
            .api_host_resource(p.get_host_id()?.to_str()?, p.get_path()?.to_str()?)
            .await
            .map_err(public_error)?
        {
            let mut out = results.get().init_resource();
            if let Some(value) = resource.mime_type {
                out.set_type(header_value(&value)?);
            }
            if let Some(value) = resource.language {
                out.set_language(header_value(&value)?);
            }
            if let Some(value) = resource.encoding {
                out.set_encoding(header_value(&value)?);
            }
            match resource.body {
                mongodb::bson::Bson::String(text) => out.set_body(text.as_bytes()),
                mongodb::bson::Bson::Binary(data) => out.set_body(&data.bytes),
                _ => return Err(public_error("Invalid discovery resource body")),
            }
        }
        Ok(())
    }

    async fn get_api_host_options(
        self: Rc<Self>,
        params: gateway_router::GetApiHostOptionsParams,
        mut results: gateway_router::GetApiHostOptionsResults,
    ) -> capnp::Result<()> {
        if let Some(classes) = self
            .repo
            .api_host_dav(params.get()?.get_host_id()?.to_str()?)
            .await
            .map_err(public_error)?
        {
            let mut dav = results.get().init_dav(classes.len() as u32);
            for (i, class) in classes.iter().enumerate() {
                dav.set(i as u32, header_value(class)?);
            }
        }
        Ok(())
    }

    async fn open_api_session(
        self: Rc<Self>,
        params: gateway_router::OpenApiSessionParams,
        mut results: gateway_router::OpenApiSessionResults,
    ) -> capnp::Result<()> {
        use crate::sandstorm_capnp::api_session_capnp::api_session;

        let p = params.get()?;
        let hash = crate::repository::token_hash(p.get_api_token()?.to_str()?);
        let (launch, opening) = match self.repo.observed_api_launch(&hash).await {
            Ok(launch) => launch,
            Err(crate::repository::ApiOpenError::Denied(status)) => {
                results.get().set_denial_status(status);
                return Ok(());
            }
            Err(crate::repository::ApiOpenError::Repository(e)) => return Err(public_error(e)),
        };
        let mut prepared = match self.prepare(&hash, launch, opening).await {
            Ok(prepared) => prepared,
            Err(e) => return deny_api(e, results),
        };
        let persistent = system_persistent::Client {
            client: prepared.view.client.clone(),
        };
        let mut wrap = persistent.add_requirements_request();
        wrap.get()
            .init_requirements(1)
            .get(0)
            .set_token_valid(&hash);
        wrap.get()
            .set_observer(capnp_rpc::new_client_from_rc(prepared.observer.clone()));
        let view = crate::sandstorm_capnp::grain_capnp::ui_view::Client {
            client: wrap.send().promise.await?.get()?.get_cap()?.client,
        };
        let new_session = |session_type| -> capnp::Result<_> {
            let mut call = view.new_session_request();
            let mut args = call.get();
            args.set_session_type(session_type);
            args.set_context(prepared.services.context());
            args.set_tab_id(&prepared.services.launch.tab);
            prepared.fill_user(args.init_user_info());
            Ok(call)
        };
        let mut call = new_session(api_session::Client::TYPE_ID)?;
        call.get()
            .get_session_params()
            .set_as::<api_session::params::Owned>(p.get_params()?)?;
        let response = api_or_legacy_session(call.send().promise.await, || async {
            // Older apps only implement WebSession and expect a parseable base path.
            let mut call = new_session(web_session::Client::TYPE_ID)?;
            call.get()
                .get_session_params()
                .init_as::<web_session::params::Builder>()
                .set_base_path("https://sandbox");
            call.send().promise.await
        })
        .await?;
        let raw = response.get()?.get_session()?;
        if let Err(error) = prepared.admit_bearer().await {
            return deny_api(error.into(), results);
        }
        let repo = self.repo.clone();
        let launch = prepared.services.launch.clone();
        tokio::task::spawn_local(async move { repo.api_last_active(&launch).await });
        results
            .get()
            .set_session(api_session::Client { client: raw.client });
        prepared.published = true;
        Ok(())
    }

    async fn open_ui_session(
        self: Rc<Self>,
        params: gateway_router::OpenUiSessionParams,
        mut results: gateway_router::OpenUiSessionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let id = p.get_session_cookie()?.to_str()?.to_owned();
        let web = p.get_params()?;
        let base = web.get_base_path()?.to_str()?;
        let attempt = self
            .repo
            .begin_browser_open(&id, base)
            .await
            .map_err(public_error)?;
        // Until the successful handoff below, returning early or dropping this
        // RPC reports failure for this attempt. The gateway releases a handed
        // off indicator on its first response.
        let mut indicator = FirstResponse {
            repo: self.repo.clone(),
            id: id.clone(),
            attempt,
            outcome: Err(crate::repository::Error::GrainUnavailable),
        };
        let (launch, opening) = self
            .repo
            .observed_app_launch(&id, base)
            .await
            .inspect_err(|error| indicator.outcome = Err(error.clone()))
            .map_err(public_error)?;
        let mut prepared = self
            .prepare(&id, launch, opening)
            .await
            .map_err(PrepareError::into_rpc)?;
        let services = &prepared.services;
        let launch = &services.launch;
        let view = &prepared.view;
        let raw = if let Some(provider) = &launch.request {
            use crate::sandstorm_capnp::powerbox_capnp::powerbox_descriptor;
            let mut call = view.new_request_session_request();
            let mut p = call.get();
            p.set_context(services.context());
            prepared.fill_user(p.reborrow().init_user_info());
            p.set_session_type(web_session::Client::TYPE_ID);
            p.reborrow()
                .get_session_params()
                .set_as::<web_session::params::Owned>(web)?;
            p.set_tab_id(&launch.tab);
            let mut list = p.init_request_info(provider.descriptors.len() as u32);
            for (i, packed) in provider.descriptors.iter().enumerate() {
                let message = crate::powerbox::descriptor::decode_descriptor(packed)?;
                list.set_with_caveats(
                    i as u32,
                    message.get_root::<powerbox_descriptor::Reader>()?,
                )?;
            }
            call.send().promise.await?.get()?.get_session()?
        } else {
            let mut call = view.new_session_request();
            let mut p = call.get();
            p.set_context(services.context());
            prepared.fill_user(p.reborrow().init_user_info());
            p.set_session_type(web_session::Client::TYPE_ID);
            p.reborrow()
                .get_session_params()
                .set_as::<web_session::params::Owned>(web)?;
            p.set_tab_id(&launch.tab);
            call.send().promise.await?.get()?.get_session()?
        };
        let persistent = system_persistent::Client { client: raw.client };
        let mut wrap = persistent.add_requirements_request();
        wrap.get()
            .set_observer(capnp_rpc::new_client_from_rc(prepared.observer.clone()));
        let session = wrap.send().promise.await?.get()?.get_cap()?;
        prepared.admit_bearer().await.map_err(public_error)?;
        let mut out = results.get();
        out.set_session(web_session::Client {
            client: session.client,
        });
        out.set_parent_origin(
            launch
                .parent
                .as_deref()
                .ok_or_else(|| public_error("Missing browser session origin"))?,
        );
        indicator.outcome = Ok(());
        out.set_loading_indicator(capnp_rpc::new_client(indicator));
        prepared.published = true;
        Ok(())
    }
}
enum PrepareError {
    Rpc(capnp::Error),
    Denied,
}
impl From<capnp::Error> for PrepareError {
    fn from(e: capnp::Error) -> Self {
        Self::Rpc(e)
    }
}
impl From<crate::repository::Error> for PrepareError {
    fn from(e: crate::repository::Error) -> Self {
        use crate::repository::Error::*;
        match e {
            Unauthorized | GuestAccessDisabled | SharedLinkUnavailable | GrainUnavailable => {
                Self::Denied
            }
            other => Self::Rpc(public_error(other)),
        }
    }
}
impl PrepareError {
    fn into_rpc(self) -> capnp::Error {
        match self {
            Self::Rpc(e) => e,
            Self::Denied => public_error("Grain session denied"),
        }
    }
}
fn deny_api(
    e: PrepareError,
    mut results: gateway_router::OpenApiSessionResults,
) -> capnp::Result<()> {
    match e {
        PrepareError::Rpc(e) => Err(e),
        PrepareError::Denied => {
            results.get().set_denial_status(403);
            Ok(())
        }
    }
}

struct PreparedSession {
    published: bool,
    admission: crate::repository::BearerAdmission,
    view: crate::sandstorm_capnp::grain_capnp::ui_view::Client,
    observer: Rc<Observer>,
    services: Rc<crate::app_services::Services>,
}
impl Drop for PreparedSession {
    fn drop(&mut self) {
        // An app can retain its context or membrane even when opening fails.
        if !self.published {
            self.observer.revoke();
        }
    }
}
impl PreparedSession {
    async fn admit_bearer(&self) -> Result<(), crate::repository::Error> {
        let services = &self.services;
        services
            .repo
            .admit_gateway_bearer(
                &services.id,
                &services.launch,
                &services.info,
                &services.mask,
                &self.admission,
            )
            .await
    }

    fn fill_user(&self, mut user: crate::sandstorm_capnp::identity_capnp::user_info::Builder<'_>) {
        let services = &self.services;
        let n = services.mask.len() as u32;
        if let (Some(profile), Some(identity), Some(grant)) = (
            &services.launch.profile,
            &services.launch.identity,
            services.launch.session_identity(),
        ) {
            user.reborrow()
                .init_display_name()
                .set_default_text(&profile.name);
            user.set_preferred_handle(&profile.handle);
            user.set_picture_url(&profile.picture_url);
            user.set_pronouns(crate::app_services::pronouns(&profile.pronoun));
            user.set_identity_id(identity);
            user.set_identity(services.identity(grant));
        } else {
            user.reborrow()
                .init_display_name()
                .set_default_text("Anonymous User");
            user.set_preferred_handle("anonymous");
        }
        let mut permissions = user.reborrow().init_permissions(n);
        let mut blob = vec![0; n.div_ceil(8) as usize];
        for (i, &allowed) in services.mask.iter().enumerate() {
            permissions.set(i as u32, allowed);
            if allowed {
                blob[i / 8] |= 1 << (i % 8);
            }
        }
        user.set_deprecated_permissions_blob(&blob);
    }
}
impl Router {
    async fn prepare(
        &self,
        id: &str,
        launch: crate::repository::AppLaunch,
        opening: crate::repository::SessionProof,
    ) -> Result<PreparedSession, PrepareError> {
        let launch = Rc::new(launch);
        tokio::select! {
            biased;
            _ = self.repo.app_revoked(id, &launch, opening) => Err(PrepareError::Denied),
            result = self.prepare_backend(id, launch.clone()) => result,
        }
    }

    async fn prepare_backend(
        &self,
        id: &str,
        launch: Rc<crate::repository::AppLaunch>,
    ) -> Result<PreparedSession, PrepareError> {
        let connection = self.backend.connect().await.map_err(public_error)?;
        let repo = self.repo.clone();
        let ticket = id.to_owned();
        let (live, released) = tokio::sync::oneshot::channel();
        let observer = Rc::new(Observer {
            handles: Default::default(),
            live: Cell::new(Some(live)),
            revoked: Cell::new(false),
        });
        let handles = Rc::downgrade(&observer);
        let subject = launch.clone();
        let (bound, binding) = tokio::sync::oneshot::channel::<crate::repository::SessionProof>();
        let backend = connection.bind_session(async move {
            let observe = async {
                if let Ok(proof) = binding.await {
                    repo.app_revoked(&ticket, &subject, proof).await;
                }
                if let Some(observer) = handles.upgrade() {
                    observer.revoke();
                }
            };
            tokio::select! { _ = observe => {}, _ = released => {} }
        });
        let supervisor = backend.supervisor(&launch.start)?;
        let view = supervisor
            .get_main_view_request()
            .send()
            .pipeline
            .get_view();
        let (info, n) = match view.get_view_info_request().send().promise.await {
            Ok(response) => {
                let info = response.get()?;
                let n = info.get_permissions()?.len();
                let capnp::dynamic_value::Reader::Struct(value) = info.into() else {
                    unreachable!()
                };
                let info = Repository::session_view_info(value)?;
                self.repo
                    .cache_view_info(&launch, &info)
                    .await
                    .map_err(public_error)?;
                (info, n)
            }
            Err(e)
                if matches!(
                    e.kind,
                    capnp::ErrorKind::Failed | capnp::ErrorKind::Unimplemented
                ) =>
            {
                (mongodb::bson::Document::new(), 0)
            }
            Err(e) => return Err(e.into()),
        };
        let proof = self
            .repo
            .session_proof(id, &launch, info, n as usize)
            .await?;
        if launch.parent.is_some() {
            self.repo
                .store_session_view(id, &proof.info, &proof.mask)
                .await?;
        }
        let info = proof.info.clone();
        let mask = proof.mask.clone();
        let admission = proof.bearer_admission();
        bound
            .send(proof)
            .map_err(|_| public_error("Grain session ended"))?;
        let services = Rc::new(crate::app_services::Services {
            repo: self.repo.clone(),
            launch: launch.clone(),
            id: id.to_owned(),
            info,
            mask,
            legacy: self.legacy.clone(),
            backend,
            supervisor,
        });
        Ok(PreparedSession {
            published: false,
            admission,
            view,
            observer,
            services,
        })
    }
}
async fn api_or_legacy_session<T, F>(
    api: capnp::Result<T>,
    legacy: impl FnOnce() -> F,
) -> capnp::Result<T>
where
    F: std::future::Future<Output = capnp::Result<T>>,
{
    match api {
        Err(error)
            if error.kind == capnp::ErrorKind::Unimplemented
                || (error.kind == capnp::ErrorKind::Failed
                    && error.extra.rsplit([';', ':']).next().is_some_and(|reason| {
                        reason
                            .trim()
                            .trim_end_matches('.')
                            .eq_ignore_ascii_case("Unsupported session type")
                    })) =>
        {
            legacy().await
        }
        result => result,
    }
}
fn header_value(value: &str) -> capnp::Result<&str> {
    axum::http::HeaderValue::from_str(value)
        .map_err(|_| public_error("Invalid discovery response header"))?;
    Ok(value)
}

fn public_error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn api_fallback_requires_an_explicitly_unsupported_type() {
        for (api, retries) in [
            (Ok("API"), 0),
            (Err(capnp::Error::unimplemented("newSession".into())), 1),
            (Err(capnp::Error::failed("remote exception: expected apiParams.hasRemoteAddress(); Unsupported session type.".into())), 1),
            (Err(capnp::Error::failed("newSession failed after initialization".into())), 0),
            (Err(capnp::Error::disconnected("Unsupported session type.".into())), 0),
        ] {
            let mut calls = 0;
            let expected = if retries == 0 { api.clone() } else { Ok("WebSession") };
            let result = api_or_legacy_session(api, || {
                calls += 1;
                std::future::ready(Ok("WebSession"))
            }).await;
            assert_eq!(calls, retries);
            assert_eq!(result.map_err(|e| e.to_string()), expected.map_err(|e| e.to_string()));
        }
    }

    struct Revoker;
    impl handle::Server for Revoker {}

    #[tokio::test]
    async fn dropping_one_claim_releases_only_its_revoker() {
        async fn register(
            observer: &system_persistent::revocation_observer::Client,
        ) -> std::rc::Weak<Revoker> {
            let handle = Rc::new(Revoker);
            let weak = Rc::downgrade(&handle);
            let mut req = observer.drop_when_revoked_request();
            req.get().set_handle(capnp_rpc::new_client_from_rc(handle));
            req.send().promise.await.unwrap();
            weak
        }
        tokio::task::LocalSet::new()
            .run_until(async {
                let (revoke, revoked) = tokio::sync::oneshot::channel();
                let (a, lost) = Observer::for_claim(async { revoked.await.unwrap() });
                let (b, _) = Observer::for_claim(std::future::pending());
                let a_handle = register(&a).await;
                let b_handle = register(&b).await;
                revoke.send(()).unwrap();
                lost.await.unwrap();
                assert!(register(&a).await.upgrade().is_none());
                assert!(a_handle.upgrade().is_none());
                assert!(b_handle.upgrade().is_some());
                drop(b);
                assert!(b_handle.upgrade().is_none());
            })
            .await;
    }
}
