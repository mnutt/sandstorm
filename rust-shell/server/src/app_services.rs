//! App-facing capabilities bound to one gateway session.
use crate::{
    repository::{AppLaunch, IdentityGrant, Repository},
    sandstorm_capnp::{
        backend_capnp::gateway_router,
        email_capnp::email_send_port,
        grain_capnp::session_context,
        hack_session_capnp::hack_session_context,
        identity_capnp::{identity, profile::Pronouns},
        identity_impl_capnp::persistent_identity,
        persistent_capnp::persistent,
        supervisor_capnp::{api_token_owner, system_persistent},
        util_capnp::static_asset,
    },
};
use capnp::capability::{Params, Results};
use std::{rc::Rc, sync::Arc};

pub(crate) mod activity;
pub(crate) mod email;
pub(crate) mod http;
pub(crate) mod network;
pub(crate) mod notification_handle;
mod powerbox;
pub(crate) use powerbox::restore_saved_object;
pub(crate) mod view;
pub(crate) mod wake_lock;

pub struct Services {
    pub repo: Arc<Repository>,
    pub launch: Rc<AppLaunch>,
    pub id: String,
    pub info: mongodb::bson::Document,
    pub mask: Vec<bool>,
    pub legacy: gateway_router::Client,
    pub backend: crate::backend::SessionBackend,
    pub supervisor: crate::sandstorm_capnp::supervisor_capnp::supervisor::Client,
}
impl Services {
    async fn authorize(&self) -> capnp::Result<()> {
        self.authorized_until().await.map(|_| ())
    }
    async fn authorized_until(&self) -> capnp::Result<i64> {
        let (current, until) = self
            .repo
            .gateway_permissions(&self.id, &self.launch, &self.info, self.mask.len())
            .await
            .map_err(error)?;
        if current != self.mask {
            return Err(error("Grain session permissions changed"));
        }
        Ok(until)
    }
    pub fn context(self: &Rc<Self>) -> session_context::Client {
        let native: hack_session_context::Client = capnp_rpc::new_client_from_rc(self.clone());
        session_context::Client {
            client: native.client,
        }
    }
    pub fn identity(self: &Rc<Self>, grant: IdentityGrant) -> identity::Client {
        identity_client(self.repo.clone(), Some(self.clone()), grant)
    }
}

pub(crate) fn identity_client(
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    grant: IdentityGrant,
) -> identity::Client {
    let native: persistent_identity::Client = capnp_rpc::new_client(Identity {
        repo,
        services,
        grant,
    });
    identity::Client {
        client: native.client,
    }
}

struct Identity {
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    grant: IdentityGrant,
}
fn error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}
impl email_send_port::Server for Services {
    async fn send(
        self: Rc<Self>,
        params: email_send_port::SendParams,
        _: email_send_port::SendResults,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let lookup = || {
            let mut request = self.legacy.get_session_mail_port_request();
            request.get().set_session_cookie(&self.id);
            request.send().promise
        };
        // The gateway may still reference the previous Meteor process after a restart.
        // Retry only the read-only lookup. A disconnected send has an uncertain outcome.
        let reply = match lookup().await {
            Err(e) if e.kind == capnp::ErrorKind::Disconnected => lookup().await?,
            result => result?,
        };
        let mut request = reply.get()?.get_port()?.send_request();
        request.get().set_email(params.get()?.get_email()?)?;
        drop(params);
        request.send().promise.await?;
        Ok(())
    }
}
impl hack_session_context::Server for Services {
    async fn obsolete_revoke_api_token(
        self: Rc<Self>,
        _: hack_session_context::ObsoleteRevokeApiTokenParams,
        _: hack_session_context::ObsoleteRevokeApiTokenResults,
    ) -> capnp::Result<()> {
        Err(error(
            "revokeApiToken() has been removed. Use offer templates instead.",
        ))
    }
    async fn obsolete_list_api_tokens(
        self: Rc<Self>,
        _: hack_session_context::ObsoleteListApiTokensParams,
        _: hack_session_context::ObsoleteListApiTokensResults,
    ) -> capnp::Result<()> {
        Err(error(
            "listApiTokens() has been removed. Use offer templates instead.",
        ))
    }
    async fn obsolete_generate_api_token(
        self: Rc<Self>,
        _: hack_session_context::ObsoleteGenerateApiTokenParams,
        _: hack_session_context::ObsoleteGenerateApiTokenResults,
    ) -> capnp::Result<()> {
        Err(error(
            "generateApiToken() has been removed. Use offer templates instead.",
        ))
    }
    async fn obsolete_get_ui_view_for_endpoint(
        self: Rc<Self>,
        _: hack_session_context::ObsoleteGetUiViewForEndpointParams,
        _: hack_session_context::ObsoleteGetUiViewForEndpointResults,
    ) -> capnp::Result<()> {
        Err(error(
            "getUiViewForEndpoint() has been removed. Use the powerbox instead.",
        ))
    }
    async fn obsolete_http_get(
        self: Rc<Self>,
        _: hack_session_context::ObsoleteHttpGetParams,
        _: hack_session_context::ObsoleteHttpGetResults,
    ) -> capnp::Result<()> {
        Err(error(
            "httpGet() has been removed. Use the powerbox instead.",
        ))
    }
    async fn get_public_id(
        self: Rc<Self>,
        _: hack_session_context::GetPublicIdParams,
        mut results: hack_session_context::GetPublicIdResults,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let (id, host, url, demo) = self
            .repo
            .grain_public_id(&self.launch)
            .await
            .map_err(error)?;
        self.authorize().await?;
        let mut out = results.get();
        out.set_public_id(&id);
        out.set_hostname(&host);
        out.set_auto_url(&url);
        out.set_is_demo_user(demo);
        Ok(())
    }
    async fn get_user_address(
        self: Rc<Self>,
        _: hack_session_context::GetUserAddressParams,
        mut results: hack_session_context::GetUserAddressResults,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let (name, email) = self
            .repo
            .grain_owner_address(&self.launch)
            .await
            .map_err(error)?;
        self.authorize().await?;
        let mut out = results.get();
        if !name.is_empty() {
            out.set_name(&name);
        }
        if let Some(email) = email {
            out.set_address(&email);
        }
        Ok(())
    }
}
pub fn pronouns(pronoun: &str) -> Pronouns {
    match pronoun {
        "female" => Pronouns::Female,
        "male" => Pronouns::Male,
        "robot" => Pronouns::Robot,
        _ => Pronouns::Neutral,
    }
}
impl persistent_identity::Server for Identity {}
impl system_persistent::Server for Identity {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for Identity {
    async fn save(
        self: Rc<Self>,
        params: Params<persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>>,
        mut results: Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        let params = params.get()?;
        if !params.has_seal_for() {
            return Err(error("An identity save requires an owner"));
        }
        let token = self
            .repo
            .save_identity(&self.grant, params.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
impl identity::Server for Identity {
    async fn get_profile(
        self: Rc<Self>,
        _: identity::GetProfileParams,
        mut results: identity::GetProfileResults,
    ) -> capnp::Result<()> {
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        let profile = self
            .repo
            .identity_profile(&self.grant)
            .await
            .map_err(error)?;
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        write_profile(profile, results.get().init_profile());
        Ok(())
    }
}

fn write_profile(
    profile: crate::read_model::Profile,
    mut out: crate::sandstorm_capnp::identity_capnp::profile::Builder<'_>,
) {
    out.reborrow()
        .init_display_name()
        .set_default_text(&profile.name);
    out.set_preferred_handle(&profile.handle);
    out.set_pronouns(pronouns(&profile.pronoun));
    if !profile.picture_url.is_empty() {
        out.set_picture(capnp_rpc::new_client(Picture(profile.picture_url)));
    }
}
struct Picture(String);
impl static_asset::Server for Picture {
    async fn get_url(
        self: Rc<Self>,
        _: static_asset::GetUrlParams,
        mut results: static_asset::GetUrlResults,
    ) -> capnp::Result<()> {
        let mut out = results.get();
        let (scheme, host_path) = self
            .0
            .split_once("://")
            .ok_or_else(|| error("Invalid picture URL"))?;
        out.set_protocol(match scheme {
            "https" => static_asset::Protocol::Https,
            "http" => static_asset::Protocol::Http,
            _ => return Err(error("Invalid picture URL")),
        });
        out.set_host_path(host_path);
        Ok(())
    }
}

pub(crate) async fn stage_capability(
    capability: capnp::capability::Client,
) -> capnp::Result<(String, String)> {
    use crate::sandstorm_capnp::{persistent_capnp::persistent, supervisor_capnp::api_token_owner};
    let proof: persistent::Client<capnp::data::Owned, api_token_owner::Owned> =
        capnp::capability::FromClientHook::new(capability.hook);
    let stage = crate::powerbox::nonce()?;
    let mut request = proof.save_request();
    request
        .get()
        .init_seal_for()
        .init_client_powerbox_offer()
        .set_session_id(&stage);
    let response = request.send().promise.await?;
    let token = std::str::from_utf8(response.get()?.get_sturdy_ref()?)
        .map_err(|_| capnp::Error::failed("Invalid staged capability".into()))?;
    Ok((stage, token.into()))
}
