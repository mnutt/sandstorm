//! Restored supervisor handles already have a saved parent. Only token drop releases the lock.
use super::{error, Repository};
use crate::sandstorm_capnp::{
    persistent_capnp::persistent,
    supervisor_capnp::{api_token_owner, persistent_handle, system_persistent},
    util_capnp::handle,
};
use mongodb::bson::Document;
use std::{rc::Rc, sync::Arc};

struct SavedHandle {
    repo: Arc<Repository>,
    template: Document,
}

pub(crate) fn client(repo: Arc<Repository>, template: Document) -> capnp::capability::Client {
    let client: persistent_handle::Client = capnp_rpc::new_client(SavedHandle { repo, template });
    client.client
}

impl handle::Server for SavedHandle {}
impl system_persistent::Server for SavedHandle {}
impl persistent_handle::Server for SavedHandle {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for SavedHandle {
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
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .repo
            .save_powerbox_grant(self.template.clone(), params.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
