//! An exported handle owns the listening task and its socket. Received UDP
//! reply capabilities refer weakly to that socket so they cannot prolong a bind.
use super::{error, upstream, Grant, Network, ReaderTask};
use crate::sandstorm_capnp::{
    ip_capnp::{ip_interface, persistent_ip_interface, tcp_port, udp_port},
    util_capnp::{byte_stream, handle},
};
use std::{
    future::Future,
    io,
    net::SocketAddr,
    rc::{Rc, Weak},
    time::Duration,
};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

impl Grant {
    async fn revoked(&self) {
        let mut changes = self.repo.network_changes();
        loop {
            changes.borrow_and_update();
            if self.check(false).await.is_err() {
                return;
            }
            let until = self.validity.lock().await.1;
            let expiry = async {
                if until == i64::MAX {
                    std::future::pending::<()>().await;
                }
                let remaining =
                    until.saturating_sub(mongodb::bson::DateTime::now().timestamp_millis());
                tokio::time::sleep(Duration::from_millis(remaining.max(0) as u64)).await;
            };
            tokio::select! { _=expiry=>(), changed=changes.changed()=>if changed.is_err(){return;} }
        }
    }
}

struct Listener {
    _task: ReaderTask,
}
impl handle::Server for Listener {}
fn listen(grant: Rc<Grant>, serve: impl Future<Output = ()> + 'static) -> handle::Client {
    let task = tokio::task::spawn_local(async move {
        tokio::select! { biased; _=grant.revoked()=>{}, _=serve=>{} }
    });
    capnp_rpc::new_client(Listener {
        _task: ReaderTask(Some(task)),
    })
}

impl persistent_ip_interface::Server for Network {}
impl ip_interface::Server for Network {
    async fn listen_tcp(
        self: Rc<Self>,
        p: ip_interface::ListenTcpParams,
        mut r: ip_interface::ListenTcpResults,
    ) -> capnp::Result<()> {
        let p = p.get()?;
        let port = p.get_port_num();
        let target = p.get_port()?;
        self.0.check(true).await?;
        // Linux dual-stack listeners serve IPv4 and IPv6. Fall back on IPv4
        // when IPv6 is unavailable, while preserving bind failures such as EADDRINUSE.
        let listener = match TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, port)).await {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AddrNotAvailable | io::ErrorKind::Unsupported
                ) || e.raw_os_error() == Some(97) =>
            {
                TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await
            }
            result => result,
        }
        .map_err(error)?;
        let grant = self.0.clone();
        r.get().set_handle(listen(grant.clone(), async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue
                    }
                    Err(_) => break,
                };
                if grant.check(false).await.is_err() {
                    break;
                }
                accept(stream, &target, grant.clone());
            }
        }));
        Ok(())
    }
    async fn listen_udp(
        self: Rc<Self>,
        p: ip_interface::ListenUdpParams,
        mut r: ip_interface::ListenUdpResults,
    ) -> capnp::Result<()> {
        let p = p.get()?;
        let target = p.get_port()?;
        self.0.check(true).await?;
        let socket = Rc::new(
            UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, p.get_port_num()))
                .await
                .map_err(error)?,
        );
        let grant = self.0.clone();
        r.get().set_handle(listen(grant.clone(), async move {
            let mut buf = vec![0; 65536];
            while let Ok((n, peer)) = socket.recv_from(&mut buf).await {
                if grant.check(false).await.is_err() {
                    break;
                }
                let mut req = target.send_request();
                req.get().set_message(&buf[..n]);
                req.get().set_return_port(capnp_rpc::new_client(Reply {
                    socket: Rc::downgrade(&socket),
                    peer,
                    grant: grant.clone(),
                }));
                if let Err(e) = req.send().promise.await {
                    if e.kind == capnp::ErrorKind::Disconnected {
                        break;
                    }
                }
            }
        }));
        Ok(())
    }
}

// Both sides can pipeline writes immediately. The downstream must be in the
// connect request before the application can return its upstream.
fn accept(stream: TcpStream, target: &tcp_port::Client, grant: Rc<Grant>) {
    let (send, received) = tokio::sync::oneshot::channel::<byte_stream::Client>();
    let peer = capnp_rpc::new_future_client(async move { received.await.map_err(error) });
    let mut request = target.connect_request();
    request.get().set_downstream(upstream(stream, peer, grant));
    let _ = send.send(request.send().pipeline.get_upstream());
}

struct Reply {
    socket: Weak<UdpSocket>,
    peer: SocketAddr,
    grant: Rc<Grant>,
}
impl udp_port::Server for Reply {
    async fn send(
        self: Rc<Self>,
        p: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.grant.check(false).await?;
        let socket = self
            .socket
            .upgrade()
            .ok_or_else(|| error("UDP listener closed"))?;
        socket
            .send_to(p.get()?.get_message()?, self.peer)
            .await
            .map_err(error)?;
        Ok(())
    }
}
