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

    pub async fn create_backup(&self, plan: &crate::repository::BackupPlan) -> Result<(), Error> {
        let connection = self.connect().await?;
        let mut request = connection.client.backup_grain_request();
        request.get().set_backup_id(&plan.id);
        request.get().set_owner_id(&plan.owner_id);
        request.get().set_grain_id(&plan.grain_id);
        write_backup_info(&plan.info, request.get().init_info())?;
        tokio::select! {
            response = request.send().promise => response.map(|_| ()).map_err(|_| uncertain()),
            _ = connection.rpc => Err(uncertain()),
        }
    }

    pub async fn restore_backup(
        &self,
        plan: &crate::repository::RestorePlan,
    ) -> Result<crate::repository::BackupInfo, Error> {
        let connection = self.connect().await?;
        let mut request = connection.client.restore_grain_request();
        request.get().set_backup_id(&plan.id);
        request.get().set_owner_id(&plan.owner_id);
        request.get().set_grain_id(&plan.grain_id);
        tokio::select! {
            response = request.send().promise => {
                let response = response.map_err(|error| match error.kind {
                    capnp::ErrorKind::Failed => (StatusCode::BAD_REQUEST,
                        "Could not restore this backup. Check that it is a valid Sandstorm ZIP file.".into()),
                    _ => uncertain(),
                })?;
                read_backup_info(response.get().map_err(|_| uncertain())?.get_info().map_err(|_| uncertain())?).map_err(|_| uncertain())
            }
            _ = connection.rpc => Err(uncertain()),
        }
    }
    async fn delete_backup(
        &self,
        repo: &crate::repository::Repository,
        id: &str,
    ) -> Result<(), Error> {
        let _guard = repo.try_lock_file(id).ok_or_else(unavailable)?;
        if let Some(plan) = repo.restore_cleanup_target(id).await? {
            let connection = self.connect().await?;
            let mut request = connection.client.delete_grain_request();
            request.get().set_owner_id(&plan.owner_id);
            request.get().set_grain_id(&plan.grain_id);
            tokio::select! {
                response = request.send().promise => { response.map_err(|_| uncertain())?; }
                _ = connection.rpc => return Err(uncertain()),
            }
        }
        let connection = self.connect().await?;
        let mut request = connection.client.delete_backup_request();
        request.get().set_backup_id(id);
        tokio::select! {
            response = request.send().promise => { response.map_err(|_| uncertain())?; }
            _ = connection.rpc => return Err(uncertain()),
        }
        repo.finish_backup_cleanup(id).await.map_err(Into::into)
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
    pub async fn collect_files(self, repo: std::sync::Arc<crate::repository::Repository>) {
        let mut changes = repo.subscribe_file_changes();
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
            let mut next_expiry = None;
            match repo.backup_cleanup().await {
                Ok((ids, expiry)) => {
                    next_expiry = expiry;
                    for id in ids {
                        failed |= self.delete_backup(&repo, &id).await.is_err();
                    }
                }
                Err(_) => failed = true,
            }
            if failed {
                eprintln!("Rust shell: file cleanup pending; will retry");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            } else {
                let expiry = async {
                    if let Some(deadline) = next_expiry {
                        let remaining = deadline
                            .saturating_sub(mongodb::bson::DateTime::now().timestamp_millis())
                            .max(0) as u64;
                        tokio::time::sleep(std::time::Duration::from_millis(remaining)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    _ = expiry => {},
                    result = changes.changed() => { if result.is_err() { return; } },
                }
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

pub(crate) fn write_backup_info(
    info: &crate::repository::BackupInfo,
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
) -> capnp::Result<crate::repository::BackupInfo> {
    use crate::repository::{BackupInfo, BackupUser};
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
