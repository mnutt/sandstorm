//! IP capabilities granted through the administrator-only Powerbox cards.
mod listener;
#[cfg(test)]
pub(crate) mod tests;
mod udp;
use super::{error, Services};
use crate::{
    repository::{NetworkChoice, Repository},
    sandstorm_capnp::{
        ip_capnp::{
            ip_network, ip_remote_host, persistent_ip_interface, persistent_ip_network, tcp_port,
        },
        persistent_capnp::persistent,
        supervisor_capnp::{api_token_owner, system_persistent},
        util_capnp::byte_stream,
    },
};
use mongodb::bson::Document;
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, ServerName},
    ClientConfig, RootCertStore,
};
use std::{
    cell::RefCell,
    future::Future,
    net::Ipv6Addr,
    rc::Rc,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{watch, Mutex},
    task::JoinHandle,
};

pub(crate) async fn client(
    repo: Arc<Repository>,
    template: Document,
    kind: NetworkChoice,
    session: Option<Rc<Services>>,
) -> capnp::Result<capnp::capability::Client> {
    let network = Network(Grant::open(repo, template, kind, session).await?);
    if kind == NetworkChoice::Interface {
        let interface: persistent_ip_interface::Client = capnp_rpc::new_client(network);
        Ok(interface.client)
    } else {
        let outbound: persistent_ip_network::Client = capnp_rpc::new_client(network);
        Ok(outbound.client)
    }
}

struct Grant {
    authority: Rc<Authority>,
    udp: udp::Bindings,
    tls: bool,
    _monitor: ReaderTask,
}

struct Authority {
    watch: Arc<crate::repository::NetworkWatch>,
    epoch: u64,
    deadline: watch::Sender<i64>,
    closed: tokio_util::sync::CancellationToken,
    validity: Mutex<(watch::Receiver<crate::repository::Observation>, bool)>,
    repo: Arc<Repository>,
    template: Document,
    session: Option<Rc<Services>>,
}

async fn expiry(mut deadlines: watch::Receiver<i64>) {
    loop {
        let until = *deadlines.borrow_and_update();
        let timer = async {
            if until == i64::MAX {
                std::future::pending::<()>().await;
            }
            let remaining = until.saturating_sub(mongodb::bson::DateTime::now().timestamp_millis());
            if remaining > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)).await;
            }
        };
        tokio::select! {
            biased;
            changed = deadlines.changed() => if changed.is_err() { return; },
            _ = timer => return,
        }
    }
}

impl Authority {
    fn live(&self) -> capnp::Result<()> {
        let state = self.watch.changes.borrow();
        if self.closed.is_cancelled()
            || !state.ready
            || state.epoch != self.epoch
            || *self.deadline.borrow() <= mongodb::bson::DateTime::now().timestamp_millis()
        {
            self.closed.cancel();
            return Err(error("Network grant revoked"));
        }
        Ok(())
    }

    async fn check(&self, fresh: bool) -> capnp::Result<()> {
        self.live()?;
        let proof = async {
            let mut validity = self.validity.lock().await;
            let (changes, cached) = &mut *validity;
            self.live()?;
            if !fresh && *cached && !changes.has_changed().unwrap_or(true) {
                return Ok(());
            }
            // Retain the previous deadline throughout the read. A cancelled
            // read must leave the cache invalid even if it consumed a wake.
            *cached = false;
            let until = self
                .watch
                .stable_read(changes, self.epoch, || async {
                    let session_until = match &self.session {
                        Some(session) => session.authorized_until().await?,
                        None => i64::MAX,
                    };
                    Ok::<_, crate::repository::Error>(
                        session_until.min(self.repo.network_deadline(&self.template).await?),
                    )
                })
                .await
                .map_err(|e| {
                    self.closed.cancel();
                    error(e)
                })?;
            self.live()?;
            self.deadline.send_if_modified(|previous| {
                let changed = *previous != until;
                *previous = until;
                changed
            });
            self.live()?;
            *cached = true;
            Ok(())
        };
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(error("Network grant revoked")),
            result = proof => result,
        }
    }

    async fn monitor(self: Rc<Self>, mut changes: watch::Receiver<crate::repository::Observation>) {
        let mut health = changes.clone();
        let recheck =
            async { while changes.changed().await.is_ok() && self.check(false).await.is_ok() {} };
        tokio::select! {
            biased;
            _ = health.wait_for(|state| !state.ready || state.epoch != self.epoch) => {},
            _ = expiry(self.deadline.subscribe()) => {},
            _ = recheck => {},
        }
        self.closed.cancel();
    }
}

impl Grant {
    async fn open(
        repo: Arc<Repository>,
        template: Document,
        kind: NetworkChoice,
        session: Option<Rc<Services>>,
    ) -> capnp::Result<Rc<Self>> {
        let watch = repo.network_watch(session.as_ref().map(|s| s.id.as_str()));
        let changes = watch.changes.subscribe();
        let epoch = changes.borrow().epoch;
        let authority = Rc::new(Authority {
            epoch,
            validity: Mutex::new((changes.clone(), false)),
            deadline: watch::channel(i64::MAX).0,
            closed: Default::default(),
            repo,
            template,
            watch,
            session,
        });
        // Track the actual grant dependencies before handing out even an idle capability.
        authority.check(true).await?;
        let task = tokio::task::spawn_local(authority.clone().monitor(changes));
        Ok(Rc::new(Grant {
            authority,
            udp: Default::default(),
            tls: kind == NetworkChoice::Tls,
            _monitor: ReaderTask(Some(task)),
        }))
    }
    fn revoked(&self) -> tokio_util::sync::WaitForCancellationFutureOwned {
        self.authority.closed.clone().cancelled_owned()
    }

    async fn run<T>(&self, operation: impl Future<Output = capnp::Result<T>>) -> capnp::Result<T> {
        self.authority.live()?;
        tokio::select! {
            biased;
            _ = self.revoked() => Err(error("Network grant revoked")),
            result = operation => { self.authority.live()?; result }
        }
    }
}

struct Network(Rc<Grant>);
impl persistent_ip_network::Server for Network {}
impl system_persistent::Server for Network {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for Network {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        self.0.authority.check(true).await?;
        let p = params.get()?;
        if !p.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .0
            .authority
            .repo
            .save_powerbox_grant(self.0.authority.template.clone(), p.get_seal_for()?)
            .await
            .map_err(error)?;
        if let Err(denied) = self.0.authority.check(false).await {
            self.0
                .authority
                .repo
                .discard_unpublished_network_grant(&token)
                .await
                .map_err(error)?;
            return Err(denied);
        }
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
impl ip_network::Server for Network {
    async fn get_remote_host(
        self: Rc<Self>,
        params: ip_network::GetRemoteHostParams,
        mut results: ip_network::GetRemoteHostResults,
    ) -> capnp::Result<()> {
        let addr = params.get()?.get_address()?;
        let addr =
            Ipv6Addr::from((u128::from(addr.get_upper64()) << 64) | u128::from(addr.get_lower64()))
                .to_canonical();
        results.get().set_host(capnp_rpc::new_client(Host {
            grant: self.0.clone(),
            address: addr.to_string(),
        }));
        Ok(())
    }
    async fn get_remote_host_by_name(
        self: Rc<Self>,
        params: ip_network::GetRemoteHostByNameParams,
        mut results: ip_network::GetRemoteHostByNameResults,
    ) -> capnp::Result<()> {
        let name = params.get()?.get_address()?.to_str()?;
        results.get().set_host(capnp_rpc::new_client(Host {
            grant: self.0.clone(),
            address: name.into(),
        }));
        Ok(())
    }
}
struct Host {
    grant: Rc<Grant>,
    address: String,
}
impl ip_remote_host::Server for Host {
    async fn get_tcp_port(
        self: Rc<Self>,
        p: ip_remote_host::GetTcpPortParams,
        mut r: ip_remote_host::GetTcpPortResults,
    ) -> capnp::Result<()> {
        r.get().set_port(capnp_rpc::new_client(Tcp {
            host: self,
            port: p.get()?.get_port_num(),
        }));
        Ok(())
    }
    async fn get_udp_port(
        self: Rc<Self>,
        p: ip_remote_host::GetUdpPortParams,
        mut r: ip_remote_host::GetUdpPortResults,
    ) -> capnp::Result<()> {
        if self.grant.tls {
            return Err(capnp::Error::unimplemented(
                "Datagram TLS is unsupported".into(),
            ));
        }
        let port = p.get()?.get_port_num();
        r.get().set_port(capnp_rpc::new_client(udp::Destination {
            host: self,
            port,
            resolved: Default::default(),
        }));
        Ok(())
    }
}

fn tls_config() -> Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots =
                RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            // Honor an installed system CA bundle for private network services too.
            if let Ok(certs) = CertificateDer::pem_file_iter("/usr/lib/ssl/cert.pem") {
                roots.add_parsable_certificates(certs.flatten());
            }
            Arc::new(
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        })
        .clone()
}
struct Tcp {
    host: Rc<Host>,
    port: u16,
}
impl tcp_port::Server for Tcp {
    async fn connect(
        self: Rc<Self>,
        p: tcp_port::ConnectParams,
        mut r: tcp_port::ConnectResults,
    ) -> capnp::Result<()> {
        let downstream = p.get()?.get_downstream()?;
        self.host.grant.authority.check(true).await?;
        let upstream = self
            .host
            .grant
            .run(async {
                let stream = TcpStream::connect((self.host.address.as_str(), self.port))
                    .await
                    .map_err(error)?;
                Ok(if self.host.grant.tls {
                    let name = ServerName::try_from(self.host.address.clone()).map_err(error)?;
                    let stream = tokio_rustls::TlsConnector::from(tls_config())
                        .connect(name, stream)
                        .await
                        .map_err(error)?;
                    self.host.grant.authority.check(false).await?;
                    upstream(stream, downstream, self.host.grant.clone())
                } else {
                    self.host.grant.authority.check(false).await?;
                    upstream(stream, downstream, self.host.grant.clone())
                })
            })
            .await?;
        r.get().set_upstream(upstream);
        Ok(())
    }
}
struct ReaderTask(Option<JoinHandle<()>>);
impl ReaderTask {
    fn detach(&mut self) {
        self.0.take();
    }
}
impl Drop for ReaderTask {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}
struct Upstream<W> {
    write: Rc<Mutex<Option<W>>>,
    closed: tokio_util::sync::CancellationToken,
    _monitor: Rc<ReaderTask>,
    grant: Rc<Grant>,
    reader: RefCell<Option<ReaderTask>>,
}
fn upstream<S: AsyncRead + AsyncWrite + Unpin + 'static>(
    stream: S,
    downstream: byte_stream::Client,
    grant: Rc<Grant>,
) -> byte_stream::Client {
    let (mut read, write) = tokio::io::split(stream);
    let write = Rc::new(Mutex::new(Some(write)));
    let closed = tokio_util::sync::CancellationToken::new();
    let monitor = {
        let (grant, closed, write) = (grant.clone(), closed.clone(), write.clone());
        Rc::new(ReaderTask(Some(tokio::task::spawn_local(async move {
            grant.revoked().await;
            closed.cancel();
            write.lock().await.take();
        }))))
    };
    let reader_monitor = monitor.clone();
    let reader_closed = closed.clone();
    let check = grant.clone();
    let reader = tokio::task::spawn_local(async move {
        let _monitor = reader_monitor;
        let pump = async {
            let mut buf = [0; 16384];
            loop {
                match read.read(&mut buf).await {
                    Ok(0) => {
                        let _ = downstream.done_request().send().promise.await;
                        break;
                    }
                    Ok(n) => {
                        if check.authority.check(false).await.is_err() {
                            break;
                        }
                        let mut req = downstream.write_request();
                        req.get().set_data(&buf[..n]);
                        if req.send().await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        };
        tokio::select! { biased; _ = reader_closed.cancelled() => {}, _ = pump => {} }
    });
    capnp_rpc::new_client(Upstream {
        write,
        closed,
        _monitor: monitor,
        grant,
        reader: RefCell::new(Some(ReaderTask(Some(reader)))),
    })
}
impl<W: AsyncWrite + Unpin + 'static> byte_stream::Server for Upstream<W> {
    async fn write(self: Rc<Self>, p: byte_stream::WriteParams) -> capnp::Result<()> {
        let send = async {
            let mut slot = self.write.lock().await;
            let write = slot.as_mut().ok_or_else(|| error("TCP stream closed"))?;
            self.grant.authority.check(false).await?;
            write.write_all(p.get()?.get_data()?).await.map_err(error)?;
            write.flush().await.map_err(error)
        };
        tokio::select! { biased; _ = self.closed.cancelled() => Err(error("TCP grant revoked")), result = send => result }
    }
    async fn done(
        self: Rc<Self>,
        _: byte_stream::DoneParams,
        _: byte_stream::DoneResults,
    ) -> capnp::Result<()> {
        let mut slot = self.write.lock().await;
        if let Some(mut write) = slot.take() {
            tokio::select! { biased; _ = self.closed.cancelled() => return Err(error("TCP grant revoked")), result = write.shutdown() => result.map_err(error)? }
        }
        // Dropping the finished upstream must still allow the peer to reply.
        if let Some(mut reader) = self.reader.take() {
            reader.detach();
        }
        Ok(())
    }
}
