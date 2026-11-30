//! Private local gateway RPC. Never mounted on the HTTP router.
use crate::{repository::Repository, sandstorm_capnp::tls_capnp::tls_key_source};
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::{rc::Rc, sync::Arc};
use tokio::net::UnixListener;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::sandstorm_capnp::supervisor_capnp::wake_lock_registrar;

struct WakeLocks {
    grain: String,
    repo: Arc<Repository>,
}

impl wake_lock_registrar::Server for WakeLocks {
    async fn publish(
        self: Rc<Self>,
        params: wake_lock_registrar::PublishParams,
        _: wake_lock_registrar::PublishResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let token = std::str::from_utf8(p.get_token()?)
            .map_err(|_| capnp::Error::failed("Invalid wake lock".into()))?;
        let caption = p.get_caption()?;
        self.repo
            .publish_wake_lock(&self.grain, token, caption)
            .await
            .map_err(|_| capnp::Error::failed("Could not publish ongoing notification".into()))
    }

    async fn release(
        self: Rc<Self>,
        params: wake_lock_registrar::ReleaseParams,
        _: wake_lock_registrar::ReleaseResults,
    ) -> capnp::Result<()> {
        let token = std::str::from_utf8(params.get()?.get_token()?)
            .map_err(|_| capnp::Error::failed("Invalid wake lock".into()))?;
        self.repo
            .release_wake_lock(&self.grain, token)
            .await
            .map_err(|_| capnp::Error::failed("Could not release ongoing notification".into()))
    }
}

struct Source(Arc<Repository>, crate::backend::Backend);
async fn stage_capability(
    capability: capnp::capability::Client,
) -> capnp::Result<(String, String)> {
    use crate::sandstorm_capnp::{persistent_capnp::persistent, supervisor_capnp::api_token_owner};
    let proof: persistent::Client<capnp::data::Owned, api_token_owner::Owned> =
        capnp::capability::FromClientHook::new(capability.hook);
    let stage = crate::powerbox::nonce()?;
    let mut request = proof.save_request();
    request
        .get()
        .init_seal_for()
        .init_client_powerbox_offer()
        .set_session_id(&stage);
    let response = request.send().promise.await?;
    let token = std::str::from_utf8(response.get()?.get_sturdy_ref()?)
        .map_err(|_| capnp::Error::failed("Invalid staged capability".into()))?;
    Ok((stage, token.into()))
}

impl tls_key_source::Server for Source {
    async fn background_activity(
        self: Rc<Self>,
        params: tls_key_source::BackgroundActivityParams,
        _: tls_key_source::BackgroundActivityResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let event = p.get_event()?;
        let grain = p.get_grain_id()?.to_str()?;
        let users = event.get_users()?;
        if !users.is_empty()
            && !self
                .0
                .activity_type_is_current(grain, event.get_type())
                .await
                .map_err(|_| capnp::Error::failed("Invalid activity type".into()))?
        {
            return Ok(());
        }
        let mut activity = crate::repository::BackgroundActivity::read(event)?;
        for user in users {
            if user.has_identity() {
                let (stage, token) = stage_capability(user.get_identity()?.client).await?;
                let leaf = self
                    .0
                    .consume_identity_proof(&stage, &token)
                    .await
                    .map_err(|_| capnp::Error::failed("Invalid activity identity".into()))?;
                activity.add_user(
                    leaf,
                    user.get_mentioned() || user.get_subscribed(),
                    user.get_can_view(),
                );
            }
        }
        self.0
            .record_background_activity(grain, &activity)
            .await
            .map_err(|_| capnp::Error::failed("Could not record background activity".into()))
    }

    async fn schedule(
        self: Rc<Self>,
        params: tls_key_source::ScheduleParams,
        _: tls_key_source::ScheduleResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let grain = p.get_grain_id()?.to_str()?;
        let job = p.get_job()?;
        let registration = crate::repository::JobRegistration::read(job)?;
        self.0
            .check_job_admission(grain)
            .await
            .map_err(|e| capnp::Error::failed(e.to_string()))?;
        let (stage, token) = stage_capability(job.get_callback()?.client).await?;
        self.0
            .register_job(grain, registration, &stage, &token)
            .await
            .map_err(|e| capnp::Error::failed(e.to_string()))
    }

    async fn report_grain_size(
        self: Rc<Self>,
        params: tls_key_source::ReportGrainSizeParams,
        _: tls_key_source::ReportGrainSizeResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.0
            .report_grain_size(p.get_grain_id()?.to_str()?, p.get_bytes())
            .await
            .map_err(|_| capnp::Error::failed("Could not record grain size".into()))
    }

    async fn wake_locks(
        self: Rc<Self>,
        params: tls_key_source::WakeLocksParams,
        mut results: tls_key_source::WakeLocksResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_registrar(capnp_rpc::new_client(WakeLocks {
                grain: params.get()?.get_grain_id()?.to_str()?.into(),
                repo: self.0.clone(),
            }));
        Ok(())
    }

    async fn make_object_token(
        self: Rc<Self>,
        params: tls_key_source::MakeObjectTokenParams,
        mut results: tls_key_source::MakeObjectTokenResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        if !p.has_ref() || !p.has_owner() {
            return Err(capnp::Error::failed(
                "Missing object reference or owner".into(),
            ));
        }
        let token = self
            .0
            .make_object_token(
                p.get_grain_id()?.to_str()?,
                p.get_ref()?,
                p.get_owner()?,
                p.get_requirements()?,
            )
            .await
            .map_err(|_| capnp::Error::failed("Could not save supervisor object".into()))?;
        results.get().set_token(token.as_bytes());
        Ok(())
    }

    async fn get_identity_id(
        self: Rc<Self>,
        params: tls_key_source::GetIdentityIdParams,
        mut results: tls_key_source::GetIdentityIdResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (stage, token) = stage_capability(p.get_identity()?.client).await?;
        let id = self
            .0
            .grain_identity_from_proof(p.get_grain_id()?.to_str()?, &stage, &token)
            .await
            .map_err(|_| capnp::Error::failed("Identity unavailable".into()))?;
        results.get().set_id(&id);
        Ok(())
    }

    async fn restore_driver(
        self: Rc<Self>,
        params: tls_key_source::RestoreDriverParams,
        mut results: tls_key_source::RestoreDriverResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let driver = self
            .0
            .restore_driver(
                p.get_grain_id()?.to_str()?,
                std::str::from_utf8(p.get_token()?)
                    .map_err(|_| capnp::Error::failed("Invalid driver token".into()))?,
            )
            .await
            .map_err(|_| capnp::Error::failed("Driver grant unavailable".into()))?;
        use crate::repository::SavedDriver;
        let client = match driver {
            SavedDriver::Identity(grant) => {
                crate::app_services::identity_client(self.0.clone(), None, grant).client
            }
            SavedDriver::Object {
                bytes,
                provider,
                parent,
            } => {
                let template = mongodb::bson::doc! {"parentToken": &parent, "requirements":[]};
                let repo = self.0.clone();
                let conditions = template.clone();
                let grain = provider.grain.clone();
                let (observer, released) = crate::app_router::Observer::until_released();
                let connection = self
                    .1
                    .connect()
                    .await
                    .map_err(|e| capnp::Error::failed(e.to_string()))?;
                let backend = connection.bind_session(async move {
                    tokio::select! { _ = released => {}, _ = repo.object_revoked(&conditions, &grain) => {} }
                });
                let supervisor = backend.supervisor(&provider)?;
                let cap = crate::app_services::restore_object(
                    supervisor,
                    &bytes,
                    self.0.clone(),
                    template,
                )
                .await?;
                let mut wrap = cap.add_requirements_request();
                wrap.get()
                    .init_requirements(1)
                    .get(0)
                    .set_token_valid(&parent);
                wrap.get().set_observer(observer);
                wrap.send().promise.await?.get()?.get_cap()?.client
            }
            SavedDriver::View(template) => {
                crate::app_services::view::client(self.0.clone(), None, template)
            }
            SavedDriver::Email(kind, template) => {
                crate::app_services::email::client(self.0.clone(), None, kind, template)
            }
            SavedDriver::Network(kind, template) => {
                crate::app_services::network::client(self.0.clone(), template, kind, None)
            }
            SavedDriver::Http(grant) => {
                crate::app_services::http::client(self.0.clone(), None, grant)
            }
        };
        results.get().get_cap().set_as_capability(client.hook);
        Ok(())
    }
    async fn drop_driver(
        self: Rc<Self>,
        params: tls_key_source::DropDriverParams,
        _: tls_key_source::DropDriverResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.0
            .drop_driver(
                p.get_grain_id()?.to_str()?,
                std::str::from_utf8(p.get_token()?)
                    .map_err(|_| capnp::Error::failed("Invalid driver token".into()))?,
            )
            .await
            .map_err(|_| capnp::Error::failed("Could not drop driver grant".into()))
    }
    async fn app_router(
        self: Rc<Self>,
        params: tls_key_source::AppRouterParams,
        mut results: tls_key_source::AppRouterResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_router(capnp_rpc::new_client(crate::app_router::Router {
                repo: self.0.clone(),
                backend: self.1.clone(),
                legacy: params.get()?.get_legacy()?,
            }));
        Ok(())
    }
    async fn watch(
        self: Rc<Self>,
        params: tls_key_source::WatchParams,
        mut results: tls_key_source::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after()?.to_str()?.to_owned();
        let keys = self
            .0
            .tls_keys(&after)
            .await
            .map_err(|_| capnp::Error::failed("TLS settings temporarily unavailable".into()))?;
        let mut out = results.get();
        out.set_version(&keys.version);
        out.set_key(&keys.key);
        out.set_cert_chain(&keys.cert_chain);
        Ok(())
    }
}

pub async fn serve(
    listener: UnixListener,
    repository: Arc<Repository>,
    backend: crate::backend::Backend,
) -> std::io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            stream = listener.accept() => {
                let (stream, _) = stream?;
                let source: tls_key_source::Client = capnp_rpc::new_client(Source(repository.clone(),backend.clone()));
                let (read, write) = stream.into_split();
                let network = twoparty::VatNetwork::new(read.compat(), write.compat_write(),
                    rpc_twoparty_capnp::Side::Server, crate::transport::options());
                connections.spawn_local(async move {
                    let _ = RpcSystem::new(Box::new(network), Some(source.client)).await;
                });
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}
