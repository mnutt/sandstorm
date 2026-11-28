//! Private local gateway RPC. Never mounted on the HTTP router.
use crate::{repository::Repository, sandstorm_capnp::tls_capnp::tls_key_source};
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::{rc::Rc, sync::Arc};
use tokio::net::UnixListener;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct Source(Arc<Repository>, crate::backend::Backend);
impl tls_key_source::Server for Source {
    async fn account_router(
        self: Rc<Self>,
        params: tls_key_source::AccountRouterParams,
        mut results: tls_key_source::AccountRouterResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_router(capnp_rpc::new_client(crate::account_router::Router {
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
