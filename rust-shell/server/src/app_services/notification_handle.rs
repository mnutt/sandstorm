//! A directly issued handle owns dismissal until its first successful save.
use super::{error, Repository};
use crate::sandstorm_capnp::{
    persistent_capnp::persistent,
    supervisor_capnp::{api_token_owner, persistent_handle, system_persistent},
    util_capnp::handle,
};
use mongodb::bson::Document;
use std::{cell::Cell, rc::Rc, sync::Arc};

struct NotificationHandle {
    repo: Arc<Repository>,
    template: Document,
    saved: Cell<bool>,
}

pub(crate) async fn admit(
    repo: Arc<Repository>,
    payload: &[u8],
) -> capnp::Result<persistent_handle::Client> {
    let invalid = |_| error("Invalid notification claim");
    let claim: Document = mongodb::bson::deserialize_from_slice(payload).map_err(invalid)?;
    let template = claim.get_document("template").map_err(invalid)?;
    let expected = crate::repository::Claim::NotificationHandle(template.clone());
    repo.admit_powerbox_claim(
        claim.get_str("session").map_err(invalid)?,
        claim.get_str("grain").map_err(invalid)?,
        claim.get_str("token").map_err(invalid)?,
        claim.get_document("requirement").map_err(invalid)?,
        &expected,
    )
    .await
    .map_err(error)?;
    // A direct handle's Drop dismisses the notification. Construct it only
    // once this driver is ready to transfer the admitted claim.
    Ok(client(repo, template.clone()))
}

pub(crate) fn client(repo: Arc<Repository>, template: Document) -> persistent_handle::Client {
    let saved = Cell::new(template.contains_key("parentToken"));
    capnp_rpc::new_client(NotificationHandle {
        repo,
        template,
        saved,
    })
}

impl Drop for NotificationHandle {
    fn drop(&mut self) {
        if self.saved.get() {
            return;
        }
        let Ok(id) = self
            .template
            .get_document("frontendRef")
            .and_then(|r| r.get_str("notificationHandle"))
        else {
            return;
        };
        let repo = self.repo.clone();
        let id = id.to_owned();
        tokio::task::spawn_local(async move {
            if let Err(error) = repo.release_unsaved_notification(&id).await {
                eprintln!("Rust shell could not release unsaved notification: {error}");
            }
        });
    }
}

impl handle::Server for NotificationHandle {}
impl system_persistent::Server for NotificationHandle {}
impl persistent_handle::Server for NotificationHandle {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for NotificationHandle {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        let already_saved = self.saved.get();
        let save = async move {
            let params = params.get()?;
            if !params.has_seal_for() {
                return Err(error("A saved capability requires an owner"));
            }
            let token = self
                .repo
                .save_powerbox_grant(self.template.clone(), params.get_seal_for()?)
                .await
                .map_err(error)?;
            self.saved.set(true);
            Ok(token)
        };
        // Keep the handle alive through commit even if the caller disconnects mid-save.
        let token = if already_saved {
            save.await?
        } else {
            tokio::task::spawn_local(save).await.map_err(error)??
        };
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
