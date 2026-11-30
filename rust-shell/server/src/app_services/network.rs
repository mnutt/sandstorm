//! IP capabilities granted through the administrator-only Powerbox cards.
mod listener;
use super::{error, Services};
use crate::{
    repository::{NetworkChoice, Repository},
    sandstorm_capnp::{
        ip_capnp::{
            ip_network, ip_remote_host, persistent_ip_interface, persistent_ip_network, tcp_port,
            udp_port,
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
    cell::{Cell, RefCell},
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    rc::Rc,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::Mutex,
    task::JoinHandle,
};

pub(crate) fn client(
    repo: Arc<Repository>,
    template: Document,
    kind: NetworkChoice,
    session: Option<Rc<Services>>,
) -> capnp::capability::Client {
    let network = Network(Rc::new(Grant {
        validity: Mutex::new((repo.network_changes(), 0)),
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

struct Grant {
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
        let session_until = match &self.session {
            Some(session) => session.authorized_until().await?,
            None => i64::MAX,
        };
        *until = session_until.min(
            self.repo
                .network_deadline(&self.template)
                .await
                .map_err(error)?,
        );
        Ok(())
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
            .save_network(self.0.template.clone(), p.get_seal_for()?)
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
        r.get().set_port(capnp_rpc::new_client(Datagrams {
            host: self,
            port,
            bindings: Default::default(),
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
    write: Mutex<W>,
    grant: Rc<Grant>,
    reader: RefCell<Option<ReaderTask>>,
}
fn upstream<S: AsyncRead + AsyncWrite + Unpin + 'static>(
    stream: S,
    downstream: byte_stream::Client,
    grant: Rc<Grant>,
) -> byte_stream::Client {
    let (mut read, write) = tokio::io::split(stream);
    let check = grant.clone();
    let reader = tokio::task::spawn_local(async move {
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
    });
    capnp_rpc::new_client(Upstream {
        write: Mutex::new(write),
        grant,
        reader: RefCell::new(Some(ReaderTask(Some(reader)))),
    })
}
impl<W: AsyncWrite + Unpin + 'static> byte_stream::Server for Upstream<W> {
    async fn write(self: Rc<Self>, p: byte_stream::WriteParams) -> capnp::Result<()> {
        let mut write = self.write.lock().await;
        self.grant.check(false).await?;
        write.write_all(p.get()?.get_data()?).await.map_err(error)?;
        write.flush().await.map_err(error)
    }
    async fn done(
        self: Rc<Self>,
        _: byte_stream::DoneParams,
        _: byte_stream::DoneResults,
    ) -> capnp::Result<()> {
        self.write.lock().await.shutdown().await.map_err(error)?;
        // Dropping the finished upstream must still allow the peer to reply.
        if let Some(mut reader) = self.reader.take() {
            reader.detach();
        }
        Ok(())
    }
}

struct Datagrams {
    host: Rc<Host>,
    port: u16,
    bindings: Mutex<HashMap<Option<usize>, Binding>>,
}
struct Binding {
    last_use: Rc<Cell<tokio::time::Instant>>,
    socket: Rc<UdpSocket>,
    _reader: ReaderTask,
}
struct Reply(Rc<UdpSocket>, Rc<Grant>);
impl udp_port::Server for Reply {
    async fn send(
        self: Rc<Self>,
        p: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.1.check(false).await?;
        self.0.send(p.get()?.get_message()?).await.map_err(error)?;
        Ok(())
    }
}
impl Datagrams {
    async fn bind(
        self: &Rc<Self>,
        key: Option<usize>,
        receiver: Option<udp_port::Client>,
    ) -> capnp::Result<Binding> {
        let address = tokio::net::lookup_host((self.host.address.as_str(), self.port))
            .await
            .map_err(error)?
            .next()
            .ok_or_else(|| error("No destination address"))?;
        let local: IpAddr = if address.is_ipv4() {
            std::net::Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv6Addr::UNSPECIFIED.into()
        };
        let socket = Rc::new(
            UdpSocket::bind(SocketAddr::new(local, 0))
                .await
                .map_err(error)?,
        );
        socket.connect(address).await.map_err(error)?;
        let last_use = Rc::new(Cell::new(tokio::time::Instant::now()));
        let owner = Rc::downgrade(self);
        let read_socket = socket.clone();
        let activity = last_use.clone();
        let grant = self.host.grant.clone();
        let task = tokio::task::spawn_local(async move {
            udp_replies(read_socket, grant, receiver, activity).await;
            if let Some(owner) = owner.upgrade() {
                owner.bindings.lock().await.remove(&key);
            }
        });
        Ok(Binding {
            socket,
            last_use,
            _reader: ReaderTask(Some(task)),
        })
    }
}

async fn udp_replies(
    socket: Rc<UdpSocket>,
    grant: Rc<Grant>,
    receiver: Option<udp_port::Client>,
    last_use: Rc<Cell<tokio::time::Instant>>,
) {
    // Ephemeral return-port bindings expire after inactivity.
    const IDLE: std::time::Duration = std::time::Duration::from_secs(120);
    let mut buf = vec![0; 65536];
    loop {
        let n = match tokio::time::timeout_at(last_use.get() + IDLE, socket.recv(&mut buf)).await {
            Ok(Ok(n)) => n,
            Err(_) if last_use.get().elapsed() < IDLE => continue,
            _ => return,
        };
        let Some(receiver) = receiver.as_ref() else {
            continue;
        };
        if grant.check(false).await.is_err() {
            return;
        }
        last_use.set(tokio::time::Instant::now());
        let mut req = receiver.send_request();
        req.get().set_message(&buf[..n]);
        req.get()
            .set_return_port(capnp_rpc::new_client(Reply(socket.clone(), grant.clone())));
        if req.send().promise.await.is_err() {
            return;
        }
    }
}

impl udp_port::Server for Datagrams {
    async fn send(
        self: Rc<Self>,
        p: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.host.grant.check(false).await?;
        let p = p.get()?;
        let receiver = p
            .has_return_port()
            .then(|| p.get_return_port())
            .transpose()?;
        let key = receiver.as_ref().map(|r| r.client.hook.get_ptr());
        let socket = {
            use std::collections::hash_map::Entry;
            let mut bindings = self.bindings.lock().await;
            let binding = match bindings.entry(key) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(self.bind(key, receiver).await?),
            };
            binding.last_use.set(tokio::time::Instant::now());
            binding.socket.clone()
        };
        socket.send(p.get_message()?).await.map_err(error)?;
        Ok(())
    }
}
