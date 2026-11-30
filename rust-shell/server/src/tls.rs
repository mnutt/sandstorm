//! Private local gateway RPC. Never mounted on the HTTP router.
use crate::{repository::Repository, sandstorm_capnp::tls_capnp::tls_key_source};
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::{rc::Rc, sync::Arc};
use tokio::net::UnixListener;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct Source(Arc<Repository>, crate::backend::Backend);
impl tls_key_source::Server for Source {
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
            SavedDriver::View(template) => {
                crate::app_services::view::client(self.0.clone(), None, template)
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
