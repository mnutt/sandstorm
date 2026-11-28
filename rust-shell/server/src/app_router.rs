//! The private gateway opens account and shared-link web sessions over the canonical app RPC
//! interfaces. The browser only receives an iframe URL and a shell lease.
use crate::{
    backend::Backend,
    repository::Repository,
    sandstorm_capnp::{
        backend_capnp::gateway_router, identity_capnp::profile::Pronouns,
        supervisor_capnp::system_persistent, util_capnp::handle, web_session_capnp::web_session,
    },
};
use capnp::traits::HasTypeId;
use std::{cell::RefCell, rc::Rc, sync::Arc};

pub struct Router {
    pub repo: Arc<Repository>,
    pub backend: Backend,
    pub legacy: gateway_router::Client,
}

struct FirstResponse(Arc<Repository>, String);
impl handle::Server for FirstResponse {}
impl Drop for FirstResponse {
    fn drop(&mut self) {
        let repo = self.0.clone();
        let id = self.1.clone();
        tokio::task::spawn_local(async move {
            let _ = repo.app_loaded(&id).await;
        });
    }
}

struct Observer {
    handles: RefCell<Vec<handle::Client>>,
    // Releasing the WebSession releases its observer and the backend RPC driver.
    _live: tokio::sync::oneshot::Sender<()>,
}
impl system_persistent::revocation_observer::Server for Observer {
    async fn drop_when_revoked(
        self: Rc<Self>,
        p: system_persistent::revocation_observer::DropWhenRevokedParams,
        _: system_persistent::revocation_observer::DropWhenRevokedResults,
    ) -> capnp::Result<()> {
        self.handles.borrow_mut().push(p.get()?.get_handle()?);
        Ok(())
    }
}
impl gateway_router::Server for Router {
    async fn open_ui_session(
        self: Rc<Self>,
        params: gateway_router::OpenUiSessionParams,
        mut results: gateway_router::OpenUiSessionResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let id = p.get_session_cookie()?.to_str()?.to_owned();
        let web = p.get_params()?;
        let launch = self
            .repo
            .app_launch(&id, web.get_base_path()?.to_str()?)
            .await
            .map_err(public_error)?;
        let connection = self.backend.connect().await.map_err(public_error)?;
        let repo = self.repo.clone();
        let ticket = id.clone();
        let (live, released) = tokio::sync::oneshot::channel();
        let observer = Rc::new(Observer {
            handles: Default::default(),
            _live: live,
        });
        let handles = Rc::downgrade(&observer);
        let launch = Rc::new(launch);
        let subject = launch.clone();
        let (bound, binding) =
            tokio::sync::oneshot::channel::<(mongodb::bson::Document, Vec<bool>, i64)>();
        let view = connection.app_view(&launch, async move {
            let observe = async {
                let remaining = subject
                    .expires
                    .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis())
                    .max(0);
                if let Ok(Ok((info, mask, until))) = tokio::time::timeout(
                    std::time::Duration::from_millis(remaining as u64),
                    binding,
                )
                .await
                {
                    repo.app_revoked(&ticket, &subject, &info, &mask, until)
                        .await;
                }
                if let Some(observer) = handles.upgrade() {
                    observer.handles.borrow_mut().clear();
                }
            };
            tokio::select! { _ = observe => {}, _ = released => {} }
        })?;
        let (info, n) = match view.get_view_info_request().send().promise.await {
            Ok(response) => {
                let info = response.get()?;
                let n = info.get_permissions()?.len();
                let capnp::dynamic_value::Reader::Struct(value) = info.into() else {
                    unreachable!()
                };
                let info = Repository::session_view_info(value)?;
                self.repo
                    .cache_view_info(&launch.grain, &info)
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
            Err(e) => return Err(e),
        };
        let (mask, until) = self
            .repo
            .gateway_permissions(&id, &launch, &info, n as usize)
            .await
            .map_err(public_error)?;
        self.repo
            .store_session_view(&id, &info, &mask)
            .await
            .map_err(public_error)?;
        bound
            .send((info, mask.clone(), until))
            .map_err(|_| public_error("Grain session ended"))?;
        let mut services = self.legacy.app_session_services_request();
        services.get().set_session_cookie(&id);
        let services = services.send().pipeline;
        let mut request = view.new_session_request();
        let mut p = request.get();
        p.set_context(services.get_context());
        p.set_session_type(web_session::Client::TYPE_ID);
        p.reborrow()
            .get_session_params()
            .set_as::<web_session::params::Owned>(web)?;
        p.set_tab_id(&launch.tab);
        let mut user = p.init_user_info();
        if let (Some(profile), Some(identity)) = (&launch.profile, &launch.identity) {
            user.reborrow()
                .init_display_name()
                .set_default_text(&profile.name);
            user.set_preferred_handle(&profile.handle);
            user.set_picture_url(&profile.picture_url);
            user.set_pronouns(match profile.pronoun.as_str() {
                "female" => Pronouns::Female,
                "male" => Pronouns::Male,
                "robot" => Pronouns::Robot,
                _ => Pronouns::Neutral,
            });
            user.set_identity_id(identity);
            user.set_identity(services.get_identity());
        } else {
            user.reborrow()
                .init_display_name()
                .set_default_text("Anonymous User");
            user.set_preferred_handle("anonymous");
        }
        let mut permissions = user.reborrow().init_permissions(n);
        let mut blob = vec![0; n.div_ceil(8) as usize];
        for (i, &allowed) in mask.iter().enumerate() {
            permissions.set(i as u32, allowed);
            if allowed {
                blob[i / 8] |= 1 << (i % 8);
            }
        }
        user.set_deprecated_permissions_blob(&blob);
        let raw = request.send().promise.await?.get()?.get_session()?;
        let persistent = system_persistent::Client { client: raw.client };
        let mut wrap = persistent.add_requirements_request();
        wrap.get()
            .set_observer(capnp_rpc::new_client_from_rc(observer));
        let session = wrap.send().promise.await?.get()?.get_cap()?;
        let mut out = results.get();
        out.set_session(web_session::Client {
            client: session.client,
        });
        out.set_parent_origin(&launch.parent);
        out.set_loading_indicator(capnp_rpc::new_client(FirstResponse(self.repo.clone(), id)));
        Ok(())
    }
}
fn public_error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}
