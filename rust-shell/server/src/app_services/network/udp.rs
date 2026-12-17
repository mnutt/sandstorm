//! Ephemeral UDP source ports belong to a return capability within a grant.
use super::{error, Grant, Host, ReaderTask};
use crate::sandstorm_capnp::ip_capnp::udp_port;
use futures::{stream::FuturesUnordered, StreamExt};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    rc::{Rc, Weak},
    time::Duration,
};
use tokio::{net::UdpSocket, time::Instant};

const IDLE: Duration = Duration::from_secs(120);
// Bound outstanding delivery RPCs per socket. Kernel UDP buffering absorbs bursts.
const DELIVERY_WINDOW: usize = 32;
type Key = (Option<usize>, bool);
#[derive(Default)]
pub(super) struct Bindings(RefCell<HashMap<Key, Binding>>);
struct Binding {
    socket: Rc<UdpSocket>,
    activity: Rc<Activity>,
    _reader: ReaderTask,
}
pub(super) struct Activity {
    last: Cell<Instant>,
    peers: RefCell<HashMap<SocketAddr, Instant>>,
    pruned: Cell<Instant>,
}
impl Activity {
    fn sent(&self, peer: SocketAddr) {
        let now = Instant::now();
        self.last.set(now);
        let mut peers = self.peers.borrow_mut();
        if now.duration_since(self.pruned.get()) >= IDLE {
            peers.retain(|_, t| now.duration_since(*t) < IDLE);
            self.pruned.set(now);
        }
        peers.insert(peer, now);
    }
    fn received(&self, peer: SocketAddr) -> bool {
        if let Some(t) = self.peers.borrow_mut().get_mut(&peer) {
            if t.elapsed() < IDLE {
                *t = Instant::now();
                self.last.set(*t);
                return true;
            }
        }
        false
    }
}

pub(super) struct Destination {
    pub(super) resolved: Cell<Option<(SocketAddr, Instant)>>,
    pub(super) host: Rc<Host>,
    pub(super) port: u16,
}
impl udp_port::Server for Destination {
    async fn send(
        self: Rc<Self>,
        p: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.host.grant.authority.check(false).await?;
        self.host
            .grant
            .run(async {
                let peer = match self.resolved.get() {
                    Some((addr, used)) if used.elapsed() < IDLE => addr,
                    _ => tokio::net::lookup_host((self.host.address.as_str(), self.port))
                        .await
                        .map_err(error)?
                        .next()
                        .ok_or_else(|| error("No destination address"))?,
                };
                self.resolved.set(Some((peer, Instant::now())));
                send_from(&self.host.grant, peer, p.get()?).await
            })
            .await
    }
}
async fn send_from(
    grant: &Rc<Grant>,
    peer: SocketAddr,
    p: udp_port::send_params::Reader<'_>,
) -> capnp::Result<()> {
    let receiver = p
        .has_return_port()
        .then(|| p.get_return_port())
        .transpose()?;
    let key = (
        receiver.as_ref().map(|c| c.client.hook.get_ptr()),
        peer.is_ipv4(),
    );
    let get = || {
        grant
            .udp
            .0
            .borrow()
            .get(&key)
            .map(|b| (b.socket.clone(), b.activity.clone()))
    };
    let (socket, activity) = if let Some(pair) = get() {
        pair
    } else {
        let local: IpAddr = if peer.is_ipv4() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv6Addr::UNSPECIFIED.into()
        };
        let socket = Rc::new(
            UdpSocket::bind(SocketAddr::new(local, 0))
                .await
                .map_err(error)?,
        );
        // A concurrent send may have created the binding during bind().
        let mut bindings = grant.udp.0.borrow_mut();
        let b = bindings.entry(key).or_insert_with(|| {
            let now = Instant::now();
            let activity = Rc::new(Activity {
                last: Cell::new(now),
                pruned: Cell::new(now),
                peers: Default::default(),
            });
            let task = tokio::task::spawn_local(ephemeral(
                socket.clone(),
                Rc::downgrade(grant),
                key,
                receiver,
                activity.clone(),
            ));
            Binding {
                socket,
                activity,
                _reader: ReaderTask(Some(task)),
            }
        });
        (b.socket.clone(), b.activity.clone())
    };
    send_datagram(grant, &socket, peer, p.get_message()?, Some(&activity)).await
}

async fn send_datagram(
    grant: &Grant,
    socket: &UdpSocket,
    peer: SocketAddr,
    message: &[u8],
    activity: Option<&Activity>,
) -> capnp::Result<()> {
    loop {
        socket.writable().await.map_err(error)?;
        grant.authority.check(false).await?;
        match socket.try_send_to(message, peer) {
            Ok(_) => {
                if let Some(activity) = activity {
                    activity.sent(peer);
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(error(e)),
        }
    }
}

async fn ephemeral(
    socket: Rc<UdpSocket>,
    grant: Weak<Grant>,
    key: Key,
    receiver: Option<udp_port::Client>,
    activity: Rc<Activity>,
) {
    let Some(revoked) = grant.upgrade().map(|g| g.revoked()) else {
        return;
    };
    let idle = async {
        loop {
            tokio::time::sleep_until(activity.last.get() + IDLE).await;
            if activity.last.get().elapsed() >= IDLE {
                return;
            }
        }
    };
    let serve = async {
        if let Some(target) = receiver {
            receive(&socket, grant.clone(), target, Some(&activity)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! { biased; _ = revoked => {}, _ = idle => {}, _ = serve => {} }
    if let Some(g) = grant.upgrade() {
        g.udp.0.borrow_mut().remove(&key);
    }
}

pub(super) async fn receive(
    socket: &Rc<UdpSocket>,
    grant: Weak<Grant>,
    target: udp_port::Client,
    activity: Option<&Rc<Activity>>,
) {
    // A listener owns its borrowed reply socket, including sends waiting for I/O.
    let listener_closed = activity
        .is_none()
        .then(tokio_util::sync::CancellationToken::new);
    let _listening = listener_closed.clone().map(|token| token.drop_guard());
    let mut buf = vec![0; 65536];
    let mut pending = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            Some(result) = pending.next(), if !pending.is_empty() => {
                if matches!(result, Err(capnp::Error {kind: capnp::ErrorKind::Disconnected, ..})) { return; }
            }
            result = socket.recv_from(&mut buf), if pending.len() < DELIVERY_WINDOW => {
                let Ok((n, peer)) = result else { return; };
                if activity.is_some_and(|a| !a.received(peer)) { continue; }
                let Some(grant) = grant.upgrade() else { return; };
                if grant.authority.check(false).await.is_err() { return; }
                let mut req = target.send_request();
                req.get().set_message(&buf[..n]);
                req.get().set_return_port(capnp_rpc::new_client(Reply {
                    socket: Rc::downgrade(socket), peer, grant, receiver: target.client.hook.get_ptr(), listener_closed: listener_closed.clone(), activity: activity.map(Rc::downgrade),
                }));
                pending.push(req.send().promise);
            }
        }
    }
}

struct Reply {
    socket: Weak<UdpSocket>,
    peer: SocketAddr,
    grant: Rc<Grant>,
    receiver: usize,
    listener_closed: Option<tokio_util::sync::CancellationToken>,
    activity: Option<Weak<Activity>>,
}
impl udp_port::Server for Reply {
    async fn send(
        self: Rc<Self>,
        p: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        let send = self.grant.run(async {
            self.grant.authority.check(false).await?;
            let p = p.get()?;
            let socket = self.socket.upgrade();
            if self.activity.is_none() && socket.is_none() {
                return Err(error("UDP listener closed"));
            }
            if socket.is_none()
                || (p.has_return_port()
                    && p.get_return_port()?.client.hook.get_ptr() != self.receiver)
            {
                return send_from(&self.grant, self.peer, p).await;
            }
            let socket = socket.ok_or_else(|| error("UDP binding closed"))?;
            let activity = self.activity.as_ref().and_then(Weak::upgrade);
            send_datagram(
                &self.grant,
                &socket,
                self.peer,
                p.get_message()?,
                activity.as_deref(),
            )
            .await
        });
        if let Some(closed) = &self.listener_closed {
            tokio::select! {
                biased;
                _ = closed.cancelled() => Err(error("UDP listener closed")),
                result = send => result,
            }
        } else {
            send.await
        }
    }
}

#[cfg(test)]
pub(super) fn has_peer(grant: &Grant, peer: SocketAddr) -> bool {
    grant
        .udp
        .0
        .borrow()
        .values()
        .any(|binding| binding.activity.peers.borrow().contains_key(&peer))
}
