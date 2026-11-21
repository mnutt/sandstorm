//! Private privileged backend connection. Browser capabilities never receive it.
use crate::{bridge::Error, sandstorm_capnp::backend_capnp::backend};
use axum::http::StatusCode;
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::path::PathBuf;
use tokio::net::UnixStream;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[derive(Clone)]
pub struct Backend(PathBuf);

pub fn unavailable() -> Error {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "The grain backend is temporarily unavailable.".into(),
    )
}
pub fn uncertain() -> Error {
    (
        StatusCode::BAD_GATEWAY,
        "Could not confirm the grain operation. It was not retried. Check the grain before trying again."
            .into(),
    )
}

impl Backend {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub async fn delete_grain(
        &self,
        repo: &crate::repository::Repository,
        job: &crate::repository::PendingGrainDeletion,
    ) -> Result<(), Error> {
        let connection = self.connect().await.map_err(|_| uncertain())?;
        let mut request = connection.client.delete_grain_request();
        request.get().set_owner_id(&job.owner_id);
        request.get().set_grain_id(&job.grain_id);
        tokio::select! {
            response = request.send().promise => { response.map_err(|_| uncertain())?; }
            _ = connection.rpc => return Err(uncertain()),
        }
        repo.finish_grain_delete(job).await.map_err(|_| uncertain())
    }

    /// Only retry idempotent filesystem cleanup, never account mutations. Pending
    /// records were committed atomically with logical removal and survive logout.
    pub async fn collect_deleted_grains(self, repo: std::sync::Arc<crate::repository::Repository>) {
        let mut changes = repo.subscribe_changes();
        loop {
            changes.borrow_and_update();
            let mut failed = false;
            match repo.pending_grain_deletes().await {
                Ok(jobs) => {
                    for job in jobs {
                        failed |= self.delete_grain(&repo, &job).await.is_err();
                    }
                }
                Err(_) => failed = true,
            }
            if failed {
                eprintln!("Rust shell: grain file cleanup pending; will retry");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            } else if changes.changed().await.is_err() {
                return;
            }
        }
    }

    pub async fn connect(&self) -> Result<Connection, Error> {
        let stream = UnixStream::connect(&self.0)
            .await
            .map_err(|_| unavailable())?;
        Ok(Connection::new(stream))
    }
}

pub struct Connection {
    client: backend::Client,
    rpc: RpcSystem<rpc_twoparty_capnp::Side>,
}
impl Connection {
    fn new(stream: UnixStream) -> Self {
        let (read, write) = stream.into_split();
        let network = twoparty::VatNetwork::new(
            read.compat(),
            write.compat_write(),
            rpc_twoparty_capnp::Side::Client,
            crate::transport::options(),
        );
        let mut rpc = RpcSystem::new(Box::new(network), None);
        let client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
        Self { client, rpc }
    }

    pub async fn shutdown_grain(self, owner: &str, grain: &str) -> Result<(), Error> {
        let mut request = self.client.shutdown_grain_request();
        request.get().set_owner_id(owner);
        request.get().set_grain_id(grain);
        // The C++ backend acknowledges the supervisor's shutdown. Disconnecting
        // this connection cannot prove success; never replay an issued mutation.
        tokio::select! {
            response = request.send().promise => response.map(|_| ()).map_err(|_| uncertain()),
            _ = self.rpc => Err(uncertain()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Service {
        calls: Rc<Cell<usize>>,
        disconnect: bool,
    }
    impl backend::Server for Service {
        async fn shutdown_grain(
            self: Rc<Self>,
            params: backend::ShutdownGrainParams,
            _: backend::ShutdownGrainResults,
        ) -> capnp::Result<()> {
            assert_eq!(params.get()?.get_owner_id()?.to_str()?, "alice");
            assert_eq!(params.get()?.get_grain_id()?.to_str()?, "grain");
            self.calls.set(self.calls.get() + 1);
            if self.disconnect {
                Err(capnp::Error::disconnected("lost backend".into()))
            } else {
                Ok(())
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_requires_acknowledgment_and_never_retries() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for disconnect in [false, true] {
                    let (client, server) = UnixStream::pair().unwrap();
                    let calls = Rc::new(Cell::new(0));
                    let service: backend::Client = capnp_rpc::new_client(Service {
                        calls: calls.clone(),
                        disconnect,
                    });
                    let (read, write) = server.into_split();
                    let network = twoparty::VatNetwork::new(
                        read.compat(),
                        write.compat_write(),
                        rpc_twoparty_capnp::Side::Server,
                        crate::transport::options(),
                    );
                    let server = tokio::task::spawn_local(RpcSystem::new(
                        Box::new(network),
                        Some(service.client),
                    ));
                    let result = tokio::time::timeout(std::time::Duration::from_secs(5),
                        Connection::new(client).shutdown_grain("alice", "grain"))
                        .await.unwrap_or_else(|error| panic!("backend response: {error}; disconnect={disconnect}; calls={}; server finished={}",calls.get(),server.is_finished()));
                    assert_eq!(result.is_err(), disconnect);
                    if disconnect {
                        assert_eq!(result.unwrap_err(), uncertain());
                    }
                    assert_eq!(calls.get(), 1);
                    server.abort();
                }
                let (client, server) = UnixStream::pair().unwrap();
                drop(server);
                assert_eq!(
                    tokio::time::timeout(std::time::Duration::from_secs(5), Connection::new(client)
                        .shutdown_grain("alice", "grain"))
                        .await.expect("closed transport").unwrap_err(),
                    uncertain()
                );
            })
            .await;
    }
}
