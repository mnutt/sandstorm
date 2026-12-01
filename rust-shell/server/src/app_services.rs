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
use capnp::{
    any_pointer,
    capability::{Client, DispatchCallResult, FromServer, Params, Results, Server},
    traits::HasTypeId,
};
use std::{ops::Deref, rc::Rc, sync::Arc};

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
    async fn inherited_context(&self) -> capnp::Result<Client> {
        let obtain = || {
            let mut request = self.legacy.app_session_services_request();
            request.get().set_session_cookie(&self.id);
            request.send().promise
        };
        // A Meteor restart can disconnect the gateway's previous target. Only
        // the read-only capability lookup is repeatable, never the app's call.
        let response = match obtain().await {
            Err(e) if e.kind == capnp::ErrorKind::Disconnected => obtain().await?,
            result => result?,
        };
        Ok(response.get()?.get_context()?.client)
    }
    pub fn context(self: &Rc<Self>) -> session_context::Client {
        let native: hack_session_context::Client = capnp_rpc::new_client_from_rc(self.clone());
        capnp_rpc::new_client(Endpoint {
            native: native.client,
            services: self.clone(),
        })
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
struct Endpoint {
    native: Client,
    services: Rc<Services>,
}
#[derive(Clone)]
struct Dispatch(Rc<Endpoint>);
impl Deref for Dispatch {
    type Target = Endpoint;
    fn deref(&self) -> &Endpoint {
        &self.0
    }
}
impl Server for Dispatch {
    fn dispatch_call(
        self,
        interface: u64,
        method: u16,
        params: Params<any_pointer::Owned>,
        results: Results<any_pointer::Owned>,
    ) -> DispatchCallResult {
        // HackSessionContext ordinals 0 and 2 are getPublicId and getUserAddress.
        let native = interface == session_context::Client::TYPE_ID
            && matches!(method, 2 | 4 | 7 | 8)
            || interface == hack_session_context::Client::TYPE_ID && matches!(method, 0 | 2);
        let promise = if native {
            self.native
                .hook
                .call(interface, method, params.hook, results.hook)
        } else {
            capnp::capability::Promise::from_future(async move {
                let target = self.services.inherited_context().await?;
                target
                    .hook
                    .call(interface, method, params.hook, results.hook)
                    .await
            })
        };
        DispatchCallResult::new(promise, false)
    }
    fn as_ptr(&self) -> usize {
        Rc::as_ptr(&self.0) as usize
    }
}
impl FromServer<Endpoint> for session_context::Client {
    type Dispatch = Dispatch;
    fn from_server(server: Rc<Endpoint>) -> Dispatch {
        Dispatch(server)
    }
}
fn error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}
impl email_send_port::Server for Services {}
impl hack_session_context::Server for Services {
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
