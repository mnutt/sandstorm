use super::*;
use crate::sandstorm_capnp::ip_capnp::udp_port;
use std::{net::Ipv4Addr, time::Duration};
use tokio::{net::UdpSocket, sync::mpsc, time::timeout};

struct ReturnPort(mpsc::UnboundedSender<Vec<u8>>);
impl udp_port::Server for ReturnPort {
    async fn send(
        self: Rc<Self>,
        params: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.0.send(params.get()?.get_message()?.to_vec()).unwrap();
        Ok(())
    }
}

struct CaptureReply(mpsc::UnboundedSender<udp_port::Client>);
impl udp_port::Server for CaptureReply {
    async fn send(
        self: Rc<Self>,
        params: udp_port::SendParams,
        _: udp_port::SendResults,
    ) -> capnp::Result<()> {
        self.0.send(params.get()?.get_return_port()?).unwrap();
        Ok(())
    }
}

async fn datagram(
    port: &udp_port::Client,
    receiver: udp_port::Client,
    data: &[u8],
) -> capnp::Result<()> {
    let mut request = port.send_request();
    request.get().set_return_port(receiver);
    request.get().set_message(data);
    request.send().promise.await?;
    Ok(())
}

pub(crate) async fn exercise(repo: Arc<Repository>) {
    let readiness = repo.network_watch(None);
    readiness
        .changes
        .subscribe()
        .wait_for(|s| s.ready)
        .await
        .unwrap();
    let open = || Grant::open(repo.clone(), Document::new(), NetworkChoice::Plain, None);
    let g = open().await.unwrap();
    let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let peer = echo.local_addr().unwrap();
    let port: udp_port::Client = capnp_rpc::new_client(udp::Destination {
        host: Rc::new(Host {
            grant: g.clone(),
            address: peer.ip().to_string(),
        }),
        port: peer.port(),
        resolved: Default::default(),
    });
    let (a, mut first) = mpsc::unbounded_channel();
    let (b, mut second) = mpsc::unbounded_channel();
    let a: udp_port::Client = capnp_rpc::new_client(ReturnPort(a));
    let b: udp_port::Client = capnp_rpc::new_client(ReturnPort(b));
    // An unsuccessful send creates no return path for that peer.
    assert!(datagram(&port, a.clone(), &vec![0; 65536]).await.is_err());
    assert!(!udp::has_peer(&g, peer));
    datagram(&port, a, b"one").await.unwrap();
    datagram(&port, b, b"two").await.unwrap();
    let mut buf = [0; 16];
    let (_, p1) = echo.recv_from(&mut buf).await.unwrap();
    let (_, p2) = echo.recv_from(&mut buf).await.unwrap();
    assert_ne!(p1, p2);
    echo.send_to(b"second", p2).await.unwrap();
    echo.send_to(b"first", p1).await.unwrap();
    assert_eq!(first.recv().await.unwrap(), b"first");
    assert_eq!(second.recv().await.unwrap(), b"second");
    let listener = Rc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
    let address = listener.local_addr().unwrap();
    let weak = Rc::downgrade(&g);
    let (returned, mut replies) = mpsc::unbounded_channel();
    let listener_task = tokio::task::spawn_local(async move {
        udp::receive(
            &listener,
            weak,
            capnp_rpc::new_client(CaptureReply(returned)),
            None,
        )
        .await;
    });
    echo.send_to(b"request", address).await.unwrap();
    let reply = replies.recv().await.unwrap();
    let held = g.authority.validity.lock().await;
    let mut request = reply.send_request();
    request.get().set_message(b"pending reply");
    let pending = request.send().promise;
    tokio::pin!(pending);
    assert!(futures::poll!(&mut pending).is_pending());
    tokio::task::yield_now().await;
    listener_task.abort();
    assert!(listener_task.await.unwrap_err().is_cancelled());
    assert!(timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .is_err());
    drop(held);
    for hard_loss in [false, true] {
        let grant = open().await.unwrap();
        let held = grant.authority.validity.lock().await;
        let waiting = grant.authority.check(true);
        let pending = grant.run(std::future::pending::<capnp::Result<()>>());
        tokio::pin!(waiting, pending);
        assert!(futures::poll!(&mut waiting).is_pending());
        assert!(futures::poll!(&mut pending).is_pending());
        grant.authority.watch.changes.send_modify(|_| {});
        if hard_loss {
            grant.authority.watch.changes.send_modify(|s| s.epoch += 1);
        } else {
            grant
                .authority
                .deadline
                .send_replace(mongodb::bson::DateTime::now().timestamp_millis() + 30);
        }
        timeout(Duration::from_secs(2), async {
            assert!(pending.await.is_err());
            assert!(waiting.await.is_err());
        })
        .await
        .unwrap();
        drop(held);
        assert!(grant.authority.check(true).await.is_err());
    }
    g.authority.check(false).await.unwrap();
}
