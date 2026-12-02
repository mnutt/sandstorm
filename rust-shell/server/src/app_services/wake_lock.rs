//! A restored wake lock refers to a callback in one running supervisor.
use super::{error, Repository};
use crate::{
    backend::Backend,
    repository::WakeLock,
    sandstorm_capnp::{
        activity_capnp::ongoing_notification,
        persistent_capnp::persistent,
        supervisor_capnp::{
            api_token_owner, persistent_ongoing_notification, supervisor, system_persistent,
        },
    },
};
use mongodb::bson::Document;
use std::{rc::Rc, sync::Arc};

struct RestoredWakeLock {
    repo: Arc<Repository>,
    template: Document,
    callback: ongoing_notification::Client,
    supervisor: supervisor::Client,
    wake: WakeLock,
    _connection: tokio::sync::oneshot::Sender<()>,
}

pub(crate) async fn restore(
    repo: Arc<Repository>,
    backend: &Backend,
    wake: WakeLock,
    template: Document,
) -> capnp::Result<capnp::capability::Client> {
    let revoked = repo
        .prepare_object_watch(&template, &wake.grain, None)
        .await
        .map_err(error)?;
    let connection = backend
        .connect()
        .await
        .map_err(|e| capnp::Error::disconnected(e.to_string()))?;
    let (live, released) = tokio::sync::oneshot::channel();
    let session = connection.bind_session(async move {
        tokio::select! { _ = released => {}, _ = revoked => {} }
    });
    let supervisor = session.running_supervisor(&wake.grain);
    let callback = live_callback(&supervisor, &wake).await?;
    let client: persistent_ongoing_notification::Client = capnp_rpc::new_client(RestoredWakeLock {
        repo,
        template,
        callback,
        supervisor,
        wake,
        _connection: live,
    });
    Ok(client.client)
}

// Only the original supervisor can confirm that this exact ID and token are still registered.
async fn live_callback(
    supervisor: &supervisor::Client,
    wake: &WakeLock,
) -> capnp::Result<ongoing_notification::Client> {
    let mut restore = supervisor.restore_request();
    restore.get().init_ref().set_wake_lock_notification(wake.id);
    restore.get().set_parent_token(wake.token.as_bytes());
    let response = restore.send().promise.await?;
    let callback: ongoing_notification::Client = response.get()?.get_cap().get_as_capability()?;
    callback.client.when_resolved().await?;
    Ok(callback)
}

impl persistent_ongoing_notification::Server for RestoredWakeLock {}
impl system_persistent::Server for RestoredWakeLock {}
impl ongoing_notification::Server for RestoredWakeLock {
    async fn cancel(
        self: Rc<Self>,
        _: ongoing_notification::CancelParams,
        _: ongoing_notification::CancelResults,
    ) -> capnp::Result<()> {
        self.repo
            .check_wake_callback(&self.wake.grain, &self.template)
            .await
            .map_err(error)?;
        self.callback.cancel_request().send().promise.await?;
        Ok(())
    }
}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for RestoredWakeLock {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        if !params.has_seal_for() {
            return Err(error("A saved wake callback requires a grain owner"));
        }
        let owner = params.get_seal_for()?;
        match owner.which()? {
            api_token_owner::Grain(grain) if !grain.get_grain_id()?.to_str()?.is_empty() => {}
            _ => return Err(error("A saved wake callback requires a grain owner")),
        }
        let _live = live_callback(&self.supervisor, &self.wake).await?;
        let token = self
            .repo
            .save_wake_callback(&self.wake.grain, &self.template, owner)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
