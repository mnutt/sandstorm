//! Private privileged backend connection. Browser capabilities never receive it.
use sandstorm_backend_schema::sandstorm_capnp;
use sandstorm_model::domain;
mod creation;
mod grain_log;
mod packages;
use crate::sandstorm_capnp::backend_capnp::backend;
use capnp_rpc::{rpc_twoparty_capnp, twoparty, RpcSystem};
use std::{path::PathBuf, time::Duration};
use tokio::net::UnixStream;
use tokio::time::Instant;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[derive(Clone)]
pub struct Backend(PathBuf);

/// Owned by the browser lease's renewal loop. Only refresh after authorization
/// succeeds, and never let a slow supervisor block the next lease renewal.
#[derive(Default)]
pub struct GrainKeepAlive {
    next: Option<Instant>,
}

impl GrainKeepAlive {
    pub async fn refresh(&mut self, backend: &Backend, grain: &str) {
        self.refresh_at(backend, grain, Instant::now()).await;
    }

    async fn refresh_at(&mut self, backend: &Backend, grain: &str, now: Instant) {
        if self.next.is_some_and(|next| now < next) {
            return;
        }

        // BackendImpl::getGrain sends keepAlive to an existing supervisor.
        // Unlike startGrain, it cannot wake a stopped grain. A missing process
        // (e.g. during restart) must not invalidate a still-authorized lease.
        let ping = async {
            let mut connection = backend.connect().await?;
            let mut request = connection.client.get_grain_request();
            request.get().set_grain_id(grain);
            connection
                .run("keep grain alive", request.send().promise)
                .await
        };
        let reason = match tokio::time::timeout(Duration::from_secs(2), ping).await {
            Ok(Ok(_)) => {
                // Leases renew every 10s. Leave room for jitter before the 60s target.
                self.next = Some(now + Duration::from_secs(40));
                return;
            }
            // getGrain reports a stopped supervisor as disconnected.
            Ok(Err(Error::Uncertain {
                source: Some(e), ..
            })) if e.kind == capnp::ErrorKind::Disconnected => return,
            Ok(Err(Error::Unavailable(_))) => "backend connection failed",
            Ok(Err(_)) => "backend RPC failed",
            Err(_) => "backend timed out",
        };
        // A backend outage affects every lease. Bound diagnostics across the whole process.
        static NEXT_WARNING: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        let mut next = NEXT_WARNING.lock().unwrap();
        if next.is_none_or(|deadline| now >= deadline) {
            *next = Some(now + Duration::from_secs(60));
            eprintln!("Rust shell: grain keepalive failed ({reason}), retrying on lease renewal");
        }
    }
}

pub enum Error {
    Unavailable(Option<std::io::Error>),
    Uncertain {
        operation: &'static str,
        source: Option<capnp::Error>,
    },
    InvalidArchive(capnp::Error),
}
impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(_) => f.write_str("The grain backend is temporarily unavailable."),
            Self::Uncertain {operation,..} => write!(f,"Could not confirm {operation}. It was not retried. Check the grain before trying again."),
            Self::InvalidArchive(_) => f.write_str("Could not restore this backup. Check that it is a valid Sandstorm ZIP file."),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unavailable(Some(e)) => Some(e),
            Self::Uncertain {
                source: Some(e), ..
            }
            | Self::InvalidArchive(e) => Some(e),
            _ => None,
        }
    }
}
pub fn unavailable() -> Error {
    Error::Unavailable(None)
}
pub fn uncertain() -> Error {
    Error::Uncertain {
        operation: "the grain operation",
        source: None,
    }
}
fn rpc_error(operation: &'static str) -> impl FnOnce(capnp::Error) -> Error {
    move |source| Error::Uncertain {
        operation,
        source: Some(source),
    }
}

impl Backend {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub async fn restore_backup(
        &self,
        plan: &crate::domain::RestorePlan,
    ) -> Result<crate::domain::BackupInfo, Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.restore_grain_request();
        request.get().set_backup_id(&plan.id);
        request.get().set_owner_id(&plan.owner_id);
        request.get().set_grain_id(&plan.grain_id);
        request.get().set_report_invalid_archive(true);
        let response = connection
            .run("restore backup", request.send().promise)
            .await?;
        let result = response
            .get()
            .map_err(rpc_error("decode restored backup"))?;
        if result.get_invalid_archive() {
            return Err(Error::InvalidArchive(capnp::Error::failed(
                "Invalid Sandstorm backup archive".into(),
            )));
        }
        if !result.has_info() {
            return Err(rpc_error("decode restored backup")(capnp::Error::failed(
                "Restore response is missing grain metadata".into(),
            )));
        }
        read_backup_info(
            result
                .get_info()
                .map_err(rpc_error("decode restored backup"))?,
        )
        .map_err(Error::InvalidArchive)
    }
    pub async fn delete_backup(&self, id: &str) -> Result<(), Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.delete_backup_request();
        request.get().set_backup_id(id);
        connection
            .run("delete backup", request.send().promise)
            .await?;
        Ok(())
    }
    pub async fn delete_user(&self, id: &str) -> Result<(), Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.delete_user_request();
        request.get().set_user_id(id);
        connection
            .run("delete user", request.send().promise)
            .await?;
        Ok(())
    }
    pub async fn delete_grain(&self, owner: &str, grain: &str) -> Result<(), Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.delete_grain_request();
        request.get().set_owner_id(owner);
        request.get().set_grain_id(grain);
        connection
            .run("delete grain", request.send().promise)
            .await?;
        Ok(())
    }

    pub async fn connect(&self) -> Result<Connection, Error> {
        let stream = UnixStream::connect(&self.0)
            .await
            .map_err(|error| Error::Unavailable(Some(error)))?;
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
            capnp::message::ReaderOptions::new(),
        );
        let mut rpc = RpcSystem::new(Box::new(network), None);
        let client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
        Self { client, rpc }
    }

    /// Drive this connection while awaiting one call. The connection owner must
    /// outlive any returned capabilities; no reconnection or mutation replay.
    async fn run<T>(
        &mut self,
        operation: &'static str,
        response: impl std::future::Future<Output = capnp::Result<T>>,
    ) -> Result<T, Error> {
        tokio::select! {
            result = response => result.map_err(rpc_error(operation)),
            result = &mut self.rpc => Err(Error::Uncertain {operation, source:result.err()}),
        }
    }
    pub async fn grain_storage_usage(mut self, owner: &str, grain: &str) -> Result<u64, Error> {
        let mut request = self.client.get_grain_storage_usage_request();
        request.get().set_owner_id(owner);
        request.get().set_grain_id(grain);
        let response = self
            .run("measure grain storage", request.send().promise)
            .await?;
        Ok(response
            .get()
            .map_err(rpc_error("measure grain storage"))?
            .get_size())
    }

    pub async fn user_storage_usage(mut self, owner: &str) -> Result<Option<u64>, Error> {
        let mut request = self.client.get_user_storage_usage_request();
        request.get().set_user_id(owner);
        let response = match self.run("read storage usage", request.send().promise).await {
            Ok(response) => response,
            Err(Error::Uncertain {
                source: Some(error),
                ..
            }) if error.kind == capnp::ErrorKind::Unimplemented => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(
            response
                .get()
                .map_err(rpc_error("read storage usage"))?
                .get_size(),
        ))
    }

    pub async fn finish_wake_lock(
        mut self,
        grain: &str,
        id: u32,
        token: &str,
        cancel: bool,
    ) -> Result<(), Error> {
        let mut req = self.client.finish_wake_lock_request();
        req.get().set_cancel(cancel);
        req.get().set_grain_id(grain);
        req.get().set_id(id);
        req.get().set_token(token.as_bytes());
        self.run("finish wake lock", req.send().promise).await?;
        Ok(())
    }

    pub async fn pin_grain_shutdown(
        &mut self,
        grain: &str,
        generation: u32,
    ) -> Result<Option<backend::shutdown_target::Client>, Error> {
        let mut request = self.client.pin_grain_shutdown_request();
        request.get().set_generation(generation);
        request.get().set_grain_id(grain);
        let response = self
            .run("locate upgrade supervisor", request.send().promise)
            .await?;
        let result = response
            .get()
            .map_err(rpc_error("locate upgrade supervisor"))?;
        result
            .has_target()
            .then(|| result.get_target())
            .transpose()
            .map_err(rpc_error("locate upgrade supervisor"))
    }

    pub async fn stop_pinned_grain(
        &mut self,
        target: backend::shutdown_target::Client,
    ) -> Result<(), Error> {
        self.run(
            "stop upgrade supervisor",
            target.stop_request().send().promise,
        )
        .await?;
        Ok(())
    }

    pub async fn shutdown_grain(mut self, owner: &str, grain: &str) -> Result<(), Error> {
        let mut request = self.client.shutdown_grain_request();
        request.get().set_owner_id(owner);
        request.get().set_grain_id(grain);
        // The C++ backend acknowledges the supervisor's shutdown. Disconnecting
        // this connection cannot prove success; never replay an issued mutation.
        self.run("restart grain", request.send().promise).await?;
        Ok(())
    }
}

pub fn write_backup_info(
    info: &crate::domain::BackupInfo,
    mut out: crate::sandstorm_capnp::grain_capnp::grain_info::Builder<'_>,
) -> Result<(), Error> {
    use crate::sandstorm_capnp::identity_capnp::profile::Pronouns;
    out.set_app_id(&info.app_id);
    out.set_app_version(info.app_version);
    out.set_title(&info.title);
    out.set_owner_identity_id(&info.owner_identity_id);
    let mut users = out.init_users(info.users.len().try_into().map_err(|_| uncertain())?);
    for (i, user) in info.users.iter().enumerate() {
        let mut row = users.reborrow().get(i as u32);
        row.set_identity_id(&user.identity_id);
        let mut credentials = row
            .reborrow()
            .init_credential_ids(user.credentials.len().try_into().map_err(|_| uncertain())?);
        for (i, credential) in user.credentials.iter().enumerate() {
            credentials.set(i as u32, credential);
        }
        let mut profile = row.init_profile();
        profile.set_preferred_handle(&user.handle);
        profile.set_pronouns(match user.pronouns.as_str() {
            "male" => Pronouns::Male,
            "female" => Pronouns::Female,
            "robot" => Pronouns::Robot,
            _ => Pronouns::Neutral,
        });
        let mut name = profile.init_display_name();
        name.set_default_text(&user.name);
        let mut translations = name.init_localizations(
            user.translations
                .len()
                .try_into()
                .map_err(|_| uncertain())?,
        );
        for (i, (locale, text)) in user.translations.iter().enumerate() {
            let mut translation = translations.reborrow().get(i as u32);
            translation.set_locale(locale);
            translation.set_text(text);
        }
    }
    Ok(())
}

fn read_backup_info(
    info: crate::sandstorm_capnp::grain_capnp::grain_info::Reader<'_>,
) -> capnp::Result<crate::domain::BackupInfo> {
    use crate::domain::{BackupInfo, BackupUser};
    use crate::sandstorm_capnp::identity_capnp::profile::Pronouns;
    let mut users = Vec::new();
    for user in info.get_users()? {
        let profile = user.get_profile()?;
        let name = profile.get_display_name()?;
        let mut credentials = Vec::new();
        for id in user.get_credential_ids()? {
            credentials.push(id?.to_str()?.to_owned());
        }
        let mut translations = Vec::new();
        for row in name.get_localizations()? {
            translations.push((
                row.get_locale()?.to_str()?.into(),
                row.get_text()?.to_str()?.into(),
            ));
        }
        users.push(BackupUser {
            identity_id: user.get_identity_id()?.to_str()?.into(),
            credentials,
            name: name.get_default_text()?.to_str()?.into(),
            translations,
            handle: profile.get_preferred_handle()?.to_str()?.into(),
            pronouns: match profile.get_pronouns()? {
                Pronouns::Male => "male",
                Pronouns::Female => "female",
                Pronouns::Robot => "robot",
                Pronouns::Neutral => "neutral",
            }
            .into(),
        });
    }
    Ok(BackupInfo {
        app_id: info.get_app_id()?.to_str()?.into(),
        app_version: info.get_app_version(),
        title: info.get_title()?.to_str()?.into(),
        owner_identity_id: info.get_owner_identity_id()?.to_str()?.into(),
        users,
    })
}

pub struct SessionBackend(backend::Client);

impl Connection {
    pub fn bind_session(
        self,
        revoked: impl std::future::Future<Output = ()> + 'static,
    ) -> SessionBackend {
        let backend = SessionBackend(self.client);
        // This connection belongs to just this web session. Ending it also
        // cuts off already-pipelined requests and outstanding app capabilities.
        let disconnect = self.rpc.get_disconnector();
        tokio::task::spawn_local(async move {
            tokio::select! {
                _ = self.rpc => {},
                _ = async { revoked.await; let _ = disconnect.await; } => {},
            }
        });
        backend
    }
}
impl SessionBackend {
    pub async fn admit_notification_handle(
        &self,
        session: &str,
        grain: &str,
        token: &str,
        requirement: &bson::Document,
        template: &bson::Document,
    ) -> capnp::Result<capnp::capability::Client> {
        let claim = bson::doc! { "session":session, "grain":grain, "token":token,
        "requirement":requirement, "template":template };
        let mut req = self.0.admit_notification_handle_request();
        req.get().set_claim(
            &bson::serialize_to_vec(&claim)
                .map_err(|_| capnp::Error::failed("Invalid notification claim".into()))?,
        );
        Ok(req.send().promise.await?.get()?.get_handle()?.client)
    }

    pub fn running_supervisor(
        &self,
        grain: &str,
    ) -> crate::sandstorm_capnp::supervisor_capnp::supervisor::Client {
        let mut request = self.0.get_grain_request();
        request.get().set_grain_id(grain);
        request.send().pipeline.get_supervisor()
    }

    pub fn supervisor(
        &self,
        launch: &crate::domain::GrainStart,
    ) -> capnp::Result<crate::sandstorm_capnp::supervisor_capnp::supervisor::Client> {
        let mut start = self.0.start_grain_request();
        write_start(launch, false, start.get())?;
        Ok(start.send().pipeline.get_supervisor())
    }
}

fn write_start(
    launch: &crate::domain::GrainStart,
    is_new: bool,
    mut params: backend::start_grain_params::Builder<'_>,
) -> capnp::Result<()> {
    params.set_is_new(is_new);
    params.set_owner_id(&launch.owner);
    params.set_grain_id(&launch.grain);
    params.set_package_id(&launch.package);
    params.set_generation(launch.generation);
    params.set_dev_mode(launch.dev);
    params.set_mount_proc(launch.mount_proc);
    let mut cmd = params.init_command();
    if !launch.command.executable.is_empty() {
        cmd.set_deprecated_executable_path(&launch.command.executable)
    }
    let mut argv = cmd.reborrow().init_argv(
        launch
            .command
            .argv
            .len()
            .try_into()
            .map_err(|_| capnp::Error::failed("Invalid manifest".into()))?,
    );
    for (i, arg) in launch.command.argv.iter().enumerate() {
        argv.set(i as u32, arg)
    }
    let mut env = cmd.init_environ(
        launch
            .command
            .environ
            .len()
            .try_into()
            .map_err(|_| capnp::Error::failed("Invalid manifest".into()))?,
    );
    for (i, pair) in launch.command.environ.iter().enumerate() {
        let mut entry = env.reborrow().get(i as u32);
        entry.set_key(&pair.key);
        entry.set_value(&pair.value)
    }
    Ok(())
}

impl From<Error> for (http::StatusCode, String) {
    fn from(error: Error) -> Self {
        use http::StatusCode;
        let status = match &error {
            Error::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Error::Uncertain { .. } => StatusCode::BAD_GATEWAY,
            Error::InvalidArchive(_) => StatusCode::BAD_REQUEST,
        };
        eprintln!("Rust shell backend: {error}");
        (status, error.to_string())
    }
}

impl Connection {
    /// Ask the backend to check admission after registering the backup for deletion.
    pub async fn create_backup(
        mut self,
        plan: &domain::BackupPlan,
        admission: backend::backup_admission::Client,
    ) -> Result<(), Error> {
        let mut request = self.client.backup_grain_checked_request();
        request.get().set_backup_id(&plan.id);
        request.get().set_owner_id(&plan.owner_id);
        request.get().set_grain_id(&plan.grain_id);
        write_backup_info(&plan.info, request.get().init_info())?;
        request.get().set_admission(admission);
        self.run("create backup", request.send().promise)
            .await
            .map(|_| ())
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
        async fn get_grain(
            self: Rc<Self>,
            params: backend::GetGrainParams,
            _: backend::GetGrainResults,
        ) -> capnp::Result<()> {
            assert_eq!(params.get()?.get_grain_id()?.to_str()?, "grain");
            self.calls.set(self.calls.get() + 1);
            if self.disconnect {
                Err(capnp::Error::disconnected("grain stopped".into()))
            } else {
                Ok(())
            }
        }

        async fn get_user_storage_usage(
            self: Rc<Self>,
            params: backend::GetUserStorageUsageParams,
            mut results: backend::GetUserStorageUsageResults,
        ) -> capnp::Result<()> {
            match params.get()?.get_user_id()?.to_str()? {
                "alice" => results.get().set_size(9_000_000_000),
                _ => {
                    return Err(capnp::Error::unimplemented(
                        "Storage usage unavailable".into(),
                    ))
                }
            }
            Ok(())
        }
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
    async fn restore_distinguishes_confirmed_bad_input_from_backend_failure() {
        struct Restore;
        impl backend::Server for Restore {
            async fn restore_grain(
                self: Rc<Self>,
                params: backend::RestoreGrainParams,
                mut results: backend::RestoreGrainResults,
            ) -> capnp::Result<()> {
                let p = params.get()?;
                assert!(p.get_report_invalid_archive());
                match p.get_backup_id()?.to_str()? {
                    "invalid" => results.get().set_invalid_archive(true),
                    "operational" => return Err(capnp::Error::failed("Restore failed".into())),
                    "invalid-text" => results
                        .get()
                        .init_info()
                        .set_title(capnp::text::Reader(&[0xff])),
                    "missing-info" => (),
                    _ => results.get().init_info().set_title("Restored"),
                }
                Ok(())
            }
        }
        tokio::task::LocalSet::new()
            .run_until(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("backend.sock");
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                let backend = Backend::new(path);
                for id in [
                    "valid",
                    "invalid",
                    "operational",
                    "invalid-text",
                    "missing-info",
                ] {
                    let plan = crate::domain::RestorePlan {
                        id: id.into(),
                        owner_id: "owner".into(),
                        grain_id: "grain".into(),
                    };
                    let serve = async {
                        let (socket, _) =
                            tokio::time::timeout(Duration::from_secs(5), listener.accept())
                                .await
                                .unwrap()
                                .unwrap();
                        let (read, write) = socket.into_split();
                        let network = twoparty::VatNetwork::new(
                            read.compat(),
                            write.compat_write(),
                            rpc_twoparty_capnp::Side::Server,
                            capnp::message::ReaderOptions::new(),
                        );
                        let service: backend::Client = capnp_rpc::new_client(Restore);
                        RpcSystem::new(Box::new(network), Some(service.client)).await
                    };
                    let result = tokio::select! {
                        result = backend.restore_backup(&plan) => result,
                        result = serve => panic!("server ended before response: {result:?}"),
                    };
                    match id {
                        "invalid" | "invalid-text" => {
                            assert!(matches!(result, Err(Error::InvalidArchive(_))))
                        }
                        "operational" | "missing-info" => {
                            assert!(matches!(result, Err(Error::Uncertain { .. })))
                        }
                        _ => assert_eq!(result.unwrap().title, "Restored"),
                    }
                }
            })
            .await;
    }

    fn serve(service: Service) -> (UnixStream, tokio::task::JoinHandle<capnp::Result<()>>) {
        let (client, server) = UnixStream::pair().unwrap();
        (client, serve_socket(server, service))
    }

    fn serve_socket(
        server: UnixStream,
        service: Service,
    ) -> tokio::task::JoinHandle<capnp::Result<()>> {
        let service: backend::Client = capnp_rpc::new_client(service);
        let (read, write) = server.into_split();
        let network = twoparty::VatNetwork::new(
            read.compat(),
            write.compat_write(),
            rpc_twoparty_capnp::Side::Server,
            capnp::message::ReaderOptions::new(),
        );
        tokio::task::spawn_local(RpcSystem::new(Box::new(network), Some(service.client)))
    }

    #[tokio::test]
    async fn lease_refresh_only_pings_running_grains_and_retries_after_restart() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let directory = tempfile::tempdir().unwrap();
                let backend = Backend::new(directory.path().join("backend"));
                let listener = tokio::net::UnixListener::bind(&backend.0).unwrap();
                let calls = Rc::new(Cell::new(0));
                let mut heartbeat = GrainKeepAlive::default();

                // A stopped supervisor can return after an app restart. Retry on
                // the next lease renewal, then throttle successful pings.
                let start = Instant::now();
                for (seconds, disconnect) in [(0, true), (10, false), (50, false)] {
                    let now = start + Duration::from_secs(seconds);
                    let accept = async {
                        let (socket, _) = listener.accept().await.unwrap();
                        serve_socket(
                            socket,
                            Service {
                                calls: calls.clone(),
                                disconnect,
                            },
                        )
                        .abort_handle()
                    };
                    let (_, server) = tokio::time::timeout(Duration::from_secs(5), async {
                        tokio::join!(heartbeat.refresh_at(&backend, "grain", now), accept)
                    })
                    .await
                    .unwrap();
                    server.abort();
                    if !disconnect {
                        // A throttled refresh must finish without any socket I/O.
                        use futures::FutureExt;
                        heartbeat
                            .refresh_at(&backend, "grain", now + Duration::from_secs(39))
                            .now_or_never()
                            .expect("ping before deadline");
                    }
                }
                assert_eq!(calls.get(), 3);
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn storage_usage_preserves_large_sizes_and_recognizes_unsupported_backends() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for (owner, expected) in [("alice", Some(9_000_000_000)), ("unsupported", None)] {
                    let (client, server) = serve(Service {
                        calls: Rc::default(),
                        disconnect: false,
                    });
                    assert_eq!(
                        Connection::new(client)
                            .user_storage_usage(owner)
                            .await
                            .unwrap(),
                        expected
                    );
                    server.abort();
                }
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_requires_acknowledgment_and_never_retries() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for disconnect in [false, true] {
                    let calls = Rc::new(Cell::new(0));
                    let (client, server) = serve(Service { calls: calls.clone(), disconnect });
                    let result = tokio::time::timeout(std::time::Duration::from_secs(5),
                        Connection::new(client).shutdown_grain("alice", "grain"))
                        .await.unwrap_or_else(|error| panic!("backend response: {error}; disconnect={disconnect}; calls={}; server finished={}",calls.get(),server.is_finished()));
                    assert_eq!(result.is_err(), disconnect);
                    if disconnect {
                        assert!(matches!(result.unwrap_err(), Error::Uncertain {..}));
                    }
                    assert_eq!(calls.get(), 1);
                    server.abort();
                }
                let (client, server) = UnixStream::pair().unwrap();
                drop(server);
                assert!(matches!(
                    tokio::time::timeout(std::time::Duration::from_secs(5), Connection::new(client)
                        .shutdown_grain("alice", "grain"))
                        .await.expect("closed transport").unwrap_err(),
                    Error::Uncertain {..}
                ));
            })
            .await;
    }
}
