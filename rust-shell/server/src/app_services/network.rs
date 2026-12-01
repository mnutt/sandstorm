//! IP capabilities granted through the administrator-only Powerbox cards.
mod listener;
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
use futures::{
    future::{LocalBoxFuture, Shared, WeakShared},
    FutureExt,
};
use mongodb::bson::Document;
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, ServerName},
    ClientConfig, RootCertStore,
};
use std::{
    cell::RefCell,
    net::Ipv6Addr,
    rc::Rc,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::Mutex,
    task::JoinHandle,
};

pub(crate) fn client(
    repo: Arc<Repository>,
    template: Document,
    kind: NetworkChoice,
    session: Option<Rc<Services>>,
) -> capnp::capability::Client {
    let watch = repo.network_watch(session.as_ref().map(|s| s.id.as_str()));
    let network = Network(Rc::new(Grant {
        validity: Mutex::new((watch.changes.subscribe(), 0)),
        watch,
        udp: Default::default(),
        revocation: Default::default(),
        repo,
        template,
        tls: kind == NetworkChoice::Tls,
        session,
    }));
    if kind == NetworkChoice::Interface {
        let interface: persistent_ip_interface::Client = capnp_rpc::new_client(network);
        interface.client
    } else {
        let outbound: persistent_ip_network::Client = capnp_rpc::new_client(network);
        outbound.client
    }
}

type Revocation = LocalBoxFuture<'static, ()>;

struct Grant {
    revocation: RefCell<Option<WeakShared<Revocation>>>,
    watch: Arc<crate::repository::NetworkWatch>,
    udp: udp::Bindings,
    validity: Mutex<(
        tokio::sync::watch::Receiver<crate::repository::Observation>,
        i64,
    )>,
    repo: Arc<Repository>,
    template: Document,
    tls: bool,
    session: Option<Rc<Services>>,
}
impl Grant {
    // New connection attempts and saves always authorize against Mongo. Socket
    // I/O can reuse the proof until a dependency changes or its deadline passes.
    async fn check(&self, fresh: bool) -> capnp::Result<()> {
        let mut validity = self.validity.lock().await;
        let (changes, until) = &mut *validity;
        if !fresh
            && !changes.has_changed().unwrap_or(true)
            && *until > mongodb::bson::DateTime::now().timestamp_millis()
        {
            return Ok(());
        }
        *until = 0;
        let state = *changes.borrow_and_update();
        if !state.ready {
            return Err(error("Grant observation unavailable"));
        }
        *until = self
            .watch
            .track(async {
                let session_until = match &self.session {
                    Some(session) => session.authorized_until().await?,
                    None => i64::MAX,
                };
                let grant_until = self
                    .repo
                    .network_deadline(&self.template)
                    .await
                    .map_err(error)?;
                Ok::<_, capnp::Error>(session_until.min(grant_until))
            })
            .await?;
        Ok(())
    }

    // Every socket for this grant shares one observer and expiry timer. The
    // observer never keeps a grant or socket alive after its last user leaves.
    fn revoked(self: &Rc<Self>) -> Shared<Revocation> {
        if let Some(existing) = self
            .revocation
            .borrow()
            .as_ref()
            .and_then(WeakShared::upgrade)
        {
            return existing;
        }
        let mut changes = self.watch.changes.subscribe();
        let epoch = changes.borrow().epoch;
        let grant = Rc::downgrade(self);
        let revoked = async move {
            loop {
                if changes.borrow_and_update().epoch != epoch {
                    return;
                }
                let until = {
                    let Some(grant) = grant.upgrade() else { return };
                    if grant.check(false).await.is_err() {
                        return;
                    }
                    let validity = grant.validity.lock().await;
                    validity.1
                };
                let expiry = async {
                    if until == i64::MAX {
                        std::future::pending::<()>().await;
                    }
                    let now = mongodb::bson::DateTime::now().timestamp_millis();
                    let remaining = until.saturating_sub(now).max(0) as u64;
                    tokio::time::sleep(std::time::Duration::from_millis(remaining)).await;
                };
                tokio::select! {
                    _ = expiry => (),
                    changed = changes.changed() => if changed.is_err() { return; },
                }
            }
        }
        .boxed_local()
        .shared();
        *self.revocation.borrow_mut() = revoked.downgrade();
        revoked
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
        self.0.check(true).await?;
        let p = params.get()?;
        if !p.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .0
            .repo
            .save_powerbox_grant(self.0.template.clone(), p.get_seal_for()?)
            .await
            .map_err(error)?;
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
        self.host.grant.check(true).await?;
        let stream = TcpStream::connect((self.host.address.as_str(), self.port))
            .await
            .map_err(error)?;
        let upstream = if self.host.grant.tls {
            let name = ServerName::try_from(self.host.address.clone()).map_err(error)?;
            let stream = tokio_rustls::TlsConnector::from(tls_config())
                .connect(name, stream)
                .await
                .map_err(error)?;
            upstream(stream, downstream, self.host.grant.clone())
        } else {
            upstream(stream, downstream, self.host.grant.clone())
        };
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
                        if check.check(false).await.is_err() {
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
            self.grant.check(false).await?;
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
