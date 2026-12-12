//! Each watch owns its RPC connection and supervisor handle for the HTTP stream's lifetime.
use super::{rpc_error, unavailable, Backend, Error, SessionBackend};
use crate::{repository::GrainStart, sandstorm_capnp::util_capnp::byte_stream};
use axum::body::Bytes;
use std::{cell::RefCell, rc::Rc, time::Duration};
use tokio::sync::{mpsc, oneshot};

const BACKLOG: usize = 8192;

struct LogSink {
    output: mpsc::Sender<Bytes>,
    done: RefCell<Option<oneshot::Sender<()>>>,
}

impl byte_stream::Server for LogSink {
    async fn write(self: Rc<Self>, params: byte_stream::WriteParams) -> capnp::Result<()> {
        if self.done.borrow().is_none() {
            return Err(capnp::Error::failed("Grain log has ended".into()));
        }
        for chunk in params.get()?.get_data()?.chunks(BACKLOG) {
            let permit = self.output.reserve().await.map_err(|_| {
                capnp::Error::disconnected("Grain log reader has disconnected".into())
            })?;
            permit.send(Bytes::copy_from_slice(chunk));
        }
        Ok(())
    }

    async fn done(
        self: Rc<Self>,
        _: byte_stream::DoneParams,
        _: byte_stream::DoneResults,
    ) -> capnp::Result<()> {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
        Ok(())
    }
}

impl Backend {
    pub(crate) async fn watch_grain_log(
        &self,
        launch: &GrainStart,
        output: mpsc::Sender<Bytes>,
        mut ready: oneshot::Sender<()>,
        heartbeat: Duration,
    ) -> Result<(), Error> {
        let (done, finished) = oneshot::channel();
        let setup = async {
            let mut connection = self.connect().await?;
            let supervisor = SessionBackend(connection.client.clone())
                .supervisor(launch)
                .map_err(rpc_error("start grain log"))?;
            let mut watch = supervisor.watch_log_request();
            watch.get().set_backlog_amount(BACKLOG as u64);
            watch.get().set_stream(capnp_rpc::new_client(LogSink {
                output: output.clone(),
                done: RefCell::new(Some(done)),
            }));
            let response = connection
                .run("watch grain log", watch.send().promise)
                .await?;
            let handle = response
                .get()
                .and_then(|r| r.get_handle())
                .map_err(rpc_error("open grain log"))?;
            Ok((connection, supervisor, handle))
        };
        let (connection, supervisor, _handle) = tokio::select! {
            biased;
            _ = ready.closed() => return Ok(()),
            _ = output.closed() => return Ok(()),
            result = setup => result?,
        };
        if ready.send(()).is_err() {
            return Ok(());
        }
        // Holding the watch handle alone does not keep an idle supervisor alive.
        // Drive the RPC connection and cancellation even during a pending keepAlive.
        let keep_alive = async {
            let mut ticks = tokio::time::interval(heartbeat);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                supervisor
                    .keep_alive_request()
                    .send()
                    .promise
                    .await
                    .map_err(rpc_error("keep grain log alive"))?;
            }
        };
        tokio::select! {
            biased;
            _ = output.closed() => Ok(()),
            result = finished => result.map_err(|_| unavailable()),
            _ = connection.rpc => Err(unavailable()),
            result = keep_alive => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandstorm_capnp::{
        backend_capnp::backend, supervisor_capnp::supervisor, util_capnp::handle,
    };
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
    use tokio::{net::UnixListener, task::LocalSet, time::timeout};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct Service(supervisor::Client);
    impl backend::Server for Service {
        async fn start_grain(
            self: Rc<Self>,
            p: backend::StartGrainParams,
            mut r: backend::StartGrainResults,
        ) -> capnp::Result<()> {
            assert_eq!(p.get()?.get_grain_id()?.to_str()?, "grain");
            r.get().set_supervisor(self.0.clone());
            Ok(())
        }
    }

    struct Watch {
        heartbeat: mpsc::UnboundedSender<()>,
        sink: RefCell<Option<oneshot::Sender<byte_stream::Client>>>,
        released: RefCell<Option<oneshot::Sender<()>>>,
        attach: RefCell<Option<oneshot::Receiver<()>>>,
    }
    struct Handle(Option<oneshot::Sender<()>>);
    impl handle::Server for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = self.0.take().unwrap().send(());
        }
    }
    impl supervisor::Server for Watch {
        async fn keep_alive(
            self: Rc<Self>,
            _: supervisor::KeepAliveParams,
            _: supervisor::KeepAliveResults,
        ) -> capnp::Result<()> {
            self.heartbeat.send(()).unwrap();
            Ok(())
        }

        async fn watch_log(
            self: Rc<Self>,
            p: supervisor::WatchLogParams,
            mut r: supervisor::WatchLogResults,
        ) -> capnp::Result<()> {
            assert_eq!(p.get()?.get_backlog_amount(), 8192);
            self.sink
                .take()
                .unwrap()
                .send(p.get()?.get_stream()?)
                .ok()
                .unwrap();
            let attach = self.attach.take().unwrap();
            attach.await.unwrap();
            r.get()
                .set_handle(capnp_rpc::new_client(Handle(self.released.take())));
            Ok(())
        }
    }

    fn launch() -> GrainStart {
        GrainStart {
            generation: 0,
            grain: "grain".into(),
            owner: "owner".into(),
            package: "package".into(),
            command: serde_json::from_str("{}").unwrap(),
            dev: false,
            mount_proc: false,
        }
    }

    #[tokio::test]
    async fn log_watch_bounds_writes_and_releases_remote_handle_on_body_drop() {
        LocalSet::new()
            .run_until(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("backend");
                let listener = UnixListener::bind(&path).unwrap();
                let (heartbeat, mut beats) = mpsc::unbounded_channel();
                let (sink, stream) = oneshot::channel();
                let (released, dropped) = oneshot::channel();
                let (attach, gate) = oneshot::channel();
                let server = tokio::task::spawn_local(async move {
                    let service: backend::Client =
                        capnp_rpc::new_client(Service(capnp_rpc::new_client(Watch {
                            heartbeat,
                            sink: RefCell::new(Some(sink)),
                            released: RefCell::new(Some(released)),
                            attach: RefCell::new(Some(gate)),
                        })));
                    let (socket, _) = listener.accept().await.unwrap();
                    let (read, write) = socket.into_split();
                    let network = twoparty::VatNetwork::new(
                        read.compat(),
                        write.compat_write(),
                        Side::Server,
                        crate::transport::options(),
                    );
                    let _ = RpcSystem::new(Box::new(network), Some(service.client)).await;
                });
                let (ready, mut opened) = oneshot::channel();
                let (output, mut body) = mpsc::channel(1);
                let watch = tokio::task::spawn_local(async move {
                    Backend::new(path)
                        .watch_grain_log(&launch(), output, ready, Duration::from_millis(20))
                        .await
                });
                let sink = timeout(Duration::from_secs(5), stream)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    opened.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
                attach.send(()).unwrap();
                timeout(Duration::from_secs(5), opened)
                    .await
                    .unwrap()
                    .unwrap();

                // With no log traffic, the watcher must renew more than once.
                for _ in 0..2 {
                    timeout(Duration::from_secs(5), beats.recv())
                        .await
                        .unwrap()
                        .unwrap();
                }
                let mut request = sink.write_request();
                let data: Vec<u8> = (0..BACKLOG * 4).map(|i| (i % 251) as u8).collect();
                request.get().set_data(&data);
                let write = request.send();
                // A subsequent non-streaming call is ordered after the streaming write.
                let mut barrier = sink.expect_size_request();
                barrier.get().set_size(0);
                let mut barrier = tokio::task::spawn_local(async move {
                    write.await.unwrap();
                    barrier.send().promise.await
                });
                assert!(timeout(Duration::from_millis(30), &mut barrier)
                    .await
                    .is_err());
                for expected in data.chunks(BACKLOG) {
                    assert_eq!(
                        timeout(Duration::from_secs(5), body.recv())
                            .await
                            .unwrap()
                            .unwrap()
                            .as_ref(),
                        expected
                    );
                }
                // expectSize is optional; its reply (including Unimplemented) is the barrier.
                let _ = timeout(Duration::from_secs(5), barrier)
                    .await
                    .unwrap()
                    .unwrap();
                drop(body);
                timeout(Duration::from_secs(5), watch)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                timeout(Duration::from_secs(5), dropped)
                    .await
                    .unwrap()
                    .unwrap();
                server.abort();
            })
            .await;
    }

    #[tokio::test]
    async fn grain_log_setup_failure_and_cancel_do_not_signal_ready() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(dir.path().join("missing"));
        let (out, _body) = mpsc::channel(1);
        let (ready, opened) = oneshot::channel();
        assert!(backend
            .watch_grain_log(&launch(), out.clone(), ready, Duration::from_secs(60))
            .await
            .is_err());
        assert!(opened.await.is_err());
        // Accept the socket but never answer watchLog. Abandoning the HTTP
        // request must release this connection even before it has a handle.
        let listener = UnixListener::bind(&backend.0).unwrap();
        let (ready, opened) = oneshot::channel();
        let launch = launch();
        let peer = async {
            use tokio::io::AsyncReadExt;
            let (mut socket, _) = listener.accept().await.unwrap();
            drop(opened);
            let mut buffered = Vec::new();
            socket.read_to_end(&mut buffered).await.unwrap();
        };
        timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(
                backend.watch_grain_log(&launch, out, ready, Duration::from_secs(60)),
                peer
            );
            result.unwrap();
        })
        .await
        .unwrap();
    }
}
