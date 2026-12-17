//! Private local gateway RPC. Never mounted on the HTTP router.
use crate::app_services::{
    activity::{read_activity, Source as ActivitySource},
    stage_capability,
};
use crate::{repository::Repository, sandstorm_capnp::tls_capnp::tls_key_source};
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::{rc::Rc, sync::Arc};
use tokio::net::UnixListener;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::sandstorm_capnp::supervisor_capnp::wake_lock_registrar;

/// Control-plane HTTPS clients also trust private roots installed in the bundle.
pub(crate) fn certificate_client() -> std::io::Result<reqwest::ClientBuilder> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    match std::fs::read("/usr/lib/ssl/cert.pem") {
        Ok(pem) => {
            for cert in
                reqwest::Certificate::from_pem_bundle(&pem).map_err(std::io::Error::other)?
            {
                builder = builder.add_root_certificate(cert);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(builder)
}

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
impl tls_key_source::Server for Source {
    async fn admit_notification_handle(
        self: Rc<Self>,
        params: tls_key_source::AdmitNotificationHandleParams,
        mut results: tls_key_source::AdmitNotificationHandleResults,
    ) -> capnp::Result<()> {
        let handle = crate::app_services::notification_handle::admit(
            self.0.clone(),
            params.get()?.get_claim()?,
        )
        .await?;
        results.get().set_handle(handle);
        Ok(())
    }

    async fn claimed_notification_handle(
        self: Rc<Self>,
        params: tls_key_source::ClaimedNotificationHandleParams,
        mut results: tls_key_source::ClaimedNotificationHandleResults,
    ) -> capnp::Result<()> {
        let template = mongodb::bson::deserialize_from_slice(params.get()?.get_save_template()?)
            .map_err(|_| capnp::Error::failed("Invalid notification handle template".into()))?;
        let handle = crate::app_services::notification_handle::client(self.0.clone(), template);
        results.get().set_handle(handle);
        Ok(())
    }

    async fn background_activity(
        self: Rc<Self>,
        params: tls_key_source::BackgroundActivityParams,
        _: tls_key_source::BackgroundActivityResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let event = p.get_event()?;
        let grain = p.get_grain_id()?.to_str()?;
        let source = ActivitySource::Background {
            generation: p.get_generation(),
            view: p.has_view().then(|| p.get_view()).transpose()?,
        };
        let Some(activity) = read_activity(&self.0, grain, event, source).await? else {
            return Ok(());
        };
        self.0
            .record_activity(grain, &activity, None)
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
        let grain = p.get_grain_id()?.to_str()?;
        let token = std::str::from_utf8(p.get_token()?)
            .map_err(|_| capnp::Error::failed("Invalid driver token".into()))?;
        let driver = self
            .0
            .restore_driver(grain, token)
            .await
            .map_err(|_| capnp::Error::failed("Driver grant unavailable".into()))?;
        use crate::repository::SavedDriver;
        let client = match &driver {
            SavedDriver::Legacy => {
                results.get().set_requires_legacy_driver(true);
                return Ok(());
            }
            SavedDriver::Identity(grant) => {
                crate::app_services::identity_client(self.0.clone(), None, grant.clone()).client
            }
            SavedDriver::Object {
                bytes,
                provider,
                parent,
            } => {
                crate::app_services::restore_saved_object(
                    self.0.clone(),
                    &self.1,
                    provider,
                    bytes,
                    parent,
                    None,
                )
                .await?
                .0
                .client
            }
            SavedDriver::WakeLock(wake, template) => {
                crate::app_services::wake_lock::restore(
                    self.0.clone(),
                    &self.1,
                    wake.clone(),
                    template.clone(),
                )
                .await?
            }
            SavedDriver::NotificationHandle(template) => {
                crate::app_services::notification_handle::client(self.0.clone(), template.clone())
                    .client
            }
            SavedDriver::View(template) => {
                crate::app_services::view::client(self.0.clone(), None, template.clone())
            }
            SavedDriver::Email(kind, template) => crate::app_services::email::client(
                self.0.clone(),
                None,
                kind.clone(),
                template.clone(),
            ),
            SavedDriver::Network(kind, template) => {
                crate::app_services::network::client(self.0.clone(), template.clone(), *kind, None)
                    .await?
            }
            SavedDriver::Http(grant) => {
                crate::app_services::http::client(self.0.clone(), None, grant.clone())
            }
        };
        client.when_resolved().await?;
        self.0
            .admit_driver(grain, token, &driver)
            .await
            .map_err(|_| capnp::Error::failed("Driver grant unavailable".into()))?;
        results.get().get_cap().set_as_capability(client.hook);
        Ok(())
    }
    async fn drop_driver(
        self: Rc<Self>,
        params: tls_key_source::DropDriverParams,
        _: tls_key_source::DropDriverResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let token = String::from_utf8_lossy(p.get_token()?);
        let grain = p.get_grain_id()?.to_str()?;
        let unavailable = |_| capnp::Error::failed("Could not drop driver grant".into());
        if let Some(wake) = self
            .0
            .drop_driver(grain, &token)
            .await
            .map_err(unavailable)?
        {
            crate::cleanup::release_wake(&self.0, &self.1, &wake)
                .await
                .map_err(|_| capnp::Error::failed("Wake lock release queued for retry".into()))?;
        }
        Ok(())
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
                dns: Default::default(),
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
            .watch_gateway_tls_keys(&after)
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
    serve_local(listener, move || {
        let source: tls_key_source::Client =
            capnp_rpc::new_client(Source(repository.clone(), backend.clone()));
        source.client
    })
    .await
}

pub(crate) async fn serve_local(
    listener: UnixListener,
    bootstrap: impl Fn() -> capnp::capability::Client,
) -> std::io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            stream = crate::transport::accept_with_retry(|| listener.accept()) => {
                let (stream, _) = stream?;
                let client = bootstrap();
                let (read, write) = stream.into_split();
                let network = twoparty::VatNetwork::new(read.compat(), write.compat_write(),
                    rpc_twoparty_capnp::Side::Server, crate::transport::options());
                connections.spawn_local(async move {
                    let _ = RpcSystem::new(Box::new(network), Some(client)).await;
                });
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}
