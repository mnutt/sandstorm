//! An exported handle owns the listening task and its socket. Received UDP
//! reply capabilities refer weakly to that socket so they cannot prolong a bind.
use super::{error, upstream, Grant, Network, ReaderTask};
use crate::sandstorm_capnp::{
    ip_capnp::{ip_interface, persistent_ip_interface, tcp_port},
    util_capnp::{byte_stream, handle},
};
use std::{future::Future, io, rc::Rc};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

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
        self.0.authority.check(true).await?;
        // Linux dual-stack listeners serve IPv4 and IPv6. Fall back on IPv4
        // when IPv6 is unavailable, while preserving bind failures such as EADDRINUSE.
        let listener = self
            .0
            .run(async {
                match TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, port)).await {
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
                .map_err(error)
            })
            .await?;
        self.0.authority.check(false).await?;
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
                if grant.authority.check(false).await.is_err() {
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
        self.0.authority.check(true).await?;
        let socket = Rc::new(
            self.0
                .run(async {
                    UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, p.get_port_num()))
                        .await
                        .map_err(error)
                })
                .await?,
        );
        self.0.authority.check(false).await?;
        let grant = self.0.clone();
        r.get().set_handle(listen(grant.clone(), async move {
            super::udp::receive(&socket, Rc::downgrade(&grant), target, None).await;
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
