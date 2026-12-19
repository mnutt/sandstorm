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
use futures::{
    future::{LocalBoxFuture, Shared},
    FutureExt,
};
use mongodb::bson::Document;
use std::{future::Future, rc::Rc, sync::Arc};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type Lifetime = Shared<LocalBoxFuture<'static, ()>>;

struct RestoredWakeLock {
    repo: Arc<Repository>,
    template: Document,
    callback: ongoing_notification::Client,
    supervisor: supervisor::Client,
    wake: WakeLock,
    revoked: Lifetime,
    _connection: oneshot::Sender<()>,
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
    let disconnected = CancellationToken::new();
    let connection_guard = disconnected.clone().drop_guard();
    let revoked = async move {
        tokio::select! { _ = disconnected.cancelled() => {}, _ = revoked => {} }
    }
    .boxed_local()
    .shared();
    let connection_revoked = revoked.clone();
    let (live, released) = oneshot::channel();
    let session = connection.bind_session(async move {
        let _guard = connection_guard;
        tokio::select! { _ = released => {}, _ = connection_revoked => {} }
    });
    let supervisor = session.running_supervisor(&wake.grain);
    let callback = live_callback(&supervisor, &wake).await?;
    let client: persistent_ongoing_notification::Client = capnp_rpc::new_client(RestoredWakeLock {
        repo,
        template,
        callback,
        supervisor,
        wake,
        revoked,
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

// A database commit can outlive either the caller or the supervisor connection.
// The writer retains ownership until the RPC has filled its result under the original watch.
async fn save_while_live(
    revoked: Lifetime,
    save: impl Future<Output = capnp::Result<String>> + 'static,
    discard: impl AsyncFnOnce(String) + 'static,
    deliver: impl FnOnce(&str) -> capnp::Result<()>,
) -> capnp::Result<()> {
    let denied = || capnp::Error::disconnected("Wake callback is no longer live".into());
    if revoked.clone().now_or_never().is_some() {
        return Err(denied());
    }
    let (reply, receive) = oneshot::channel();
    let (delivered, confirmation) = oneshot::channel();
    tokio::task::spawn_local(async move {
        match save.await {
            Ok(token) => {
                if reply.send(Ok(token.clone())).is_err() || confirmation.await.is_err() {
                    discard(token).await;
                }
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    });
    let token = tokio::select! {
        biased;
        _ = revoked.clone() => return Err(denied()),
        result = receive => result.map_err(|_| denied())??,
    };
    if revoked.now_or_never().is_some() {
        return Err(denied());
    }
    deliver(&token)?;
    let _ = delivered.send(());
    Ok(())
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
        let request = params.get()?;
        if !request.has_seal_for() {
            return Err(error("A saved wake callback requires a grain owner"));
        }
        let grain = match request.get_seal_for()?.which()? {
            api_token_owner::Grain(grain) if !grain.get_grain_id()?.to_str()?.is_empty() => {
                grain.get_grain_id()?.to_str()?.to_owned()
            }
            _ => return Err(error("A saved wake callback requires a grain owner")),
        };
        let _live = live_callback(&self.supervisor, &self.wake).await?;
        let repo = self.repo.clone();
        save_while_live(
            self.revoked.clone(),
            async move {
                self.repo
                    .save_wake_callback(
                        &self.wake.grain,
                        &self.template,
                        params.get()?.get_seal_for()?,
                    )
                    .await
                    .map_err(error)
            },
            async move |token| {
                if let Err(err) = repo.release_undelivered_wake_child(&grain, &token).await {
                    eprintln!("Could not release an undelivered wake callback: {err}");
                }
            },
            |token| results.get().set_sturdy_ref(token.as_bytes()),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reset_during_wake_save_releases_only_the_undelivered_child() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (reset, generation) = oneshot::channel::<()>();
                let revoked = async {
                    let _ = generation.await;
                }
                .boxed_local()
                .shared();
                let (started, writing) = oneshot::channel();
                let (finish, commit) = oneshot::channel();
                let (removed, cleanup) = oneshot::channel();
                let mut saving = Box::pin(save_while_live(
                    revoked,
                    async move {
                        started.send(()).unwrap();
                        commit.await.unwrap();
                        Ok("child".to_owned())
                    },
                    async move |token| {
                        removed.send(token).unwrap();
                    },
                    |_| panic!("disclosed after reset"),
                ));
                tokio::select! {
                    _ = writing => {},
                    _ = &mut saving => panic!("save finished before commit"),
                }
                reset.send(()).unwrap();
                assert!(saving.await.is_err());
                finish.send(()).unwrap();
                assert_eq!(cleanup.await.unwrap(), "child");

                let (removed, cleanup) = oneshot::channel();
                save_while_live(
                    std::future::pending().boxed_local().shared(),
                    async { Ok("new-child".to_owned()) },
                    async move |token| {
                        removed.send(token).unwrap();
                    },
                    |token| {
                        assert_eq!(token, "new-child");
                        Ok(())
                    },
                )
                .await
                .unwrap();
                assert!(cleanup.await.is_err());
            })
            .await;
    }
}
