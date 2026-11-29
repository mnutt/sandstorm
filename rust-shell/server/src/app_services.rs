//! App-facing capabilities bound to one gateway session. Session identities
//! implement PersistentIdentity locally. Claimed identities retain their driver for persistence.
use crate::{
    repository::{AppLaunch, Repository},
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

mod powerbox;

pub struct Services {
    pub repo: Arc<Repository>,
    pub launch: Rc<AppLaunch>,
    pub id: String,
    pub info: mongodb::bson::Document,
    pub mask: Vec<bool>,
    pub legacy: gateway_router::Client,
    pub backend: crate::backend::SessionBackend,
    pub supervisor: crate::sandstorm_capnp::supervisor_capnp::supervisor::Client,
    pub observer: std::rc::Weak<crate::app_router::Observer>,
}
impl Services {
    async fn authorize(&self) -> capnp::Result<()> {
        let (current, _) = self
            .repo
            .gateway_permissions(&self.id, &self.launch, &self.info, self.mask.len())
            .await
            .map_err(error)?;
        if current != self.mask {
            return Err(error("Grain session permissions changed"));
        }
        Ok(())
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
            interface: hack_session_context::Client::TYPE_ID,
            inherited: Inherited::Session(self.clone()),
        })
    }
    pub fn identity(self: &Rc<Self>) -> identity::Client {
        let native: persistent_identity::Client = capnp_rpc::new_client_from_rc(self.clone());
        identity::Client {
            client: native.client,
        }
    }
    fn claimed_identity(self: &Rc<Self>, account: String, driver: Client) -> identity::Client {
        let native: identity::Client = capnp_rpc::new_client(ClaimedIdentity {
            account,
            services: self.clone(),
        });
        capnp_rpc::new_client(Endpoint {
            native: native.client,
            interface: identity::Client::TYPE_ID,
            inherited: Inherited::Driver(driver),
        })
    }
}

struct Endpoint {
    native: Client,
    interface: u64,
    inherited: Inherited,
}
enum Inherited {
    Session(Rc<Services>),
    Driver(Client),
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
        let native = (self.interface == hack_session_context::Client::TYPE_ID
            && interface == session_context::Client::TYPE_ID
            && matches!(method, 2 | 4 | 7))
            || interface == self.interface
                && (interface == identity::Client::TYPE_ID || matches!(method, 0 | 2));
        let promise = if native {
            self.native
                .hook
                .call(interface, method, params.hook, results.hook)
        } else {
            capnp::capability::Promise::from_future(async move {
                let target = match &self.inherited {
                    Inherited::Session(s) => s.inherited_context().await?,
                    Inherited::Driver(c) => c.clone(),
                };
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
impl FromServer<Endpoint> for identity::Client {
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
impl persistent_identity::Server for Services {}
impl system_persistent::Server for Services {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for Services {
    async fn save(
        self: Rc<Self>,
        params: Params<persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>>,
        mut results: Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let params = params.get()?;
        if !params.has_seal_for() {
            return Err(error("An identity save requires an owner"));
        }
        let token = self
            .repo
            .save_session_identity(&self.launch, params.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(token.as_bytes())
    }
}
impl identity::Server for Services {
    async fn get_profile(
        self: Rc<Self>,
        _: identity::GetProfileParams,
        mut results: identity::GetProfileResults,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let profile = self
            .repo
            .visitor_profile(&self.launch)
            .await
            .map_err(error)?;
        self.authorize().await?;
        write_profile(profile, results.get().init_profile());
        Ok(())
    }
}

struct ClaimedIdentity {
    account: String,
    services: Rc<Services>,
}
impl identity::Server for ClaimedIdentity {
    async fn get_profile(
        self: Rc<Self>,
        _: identity::GetProfileParams,
        mut results: identity::GetProfileResults,
    ) -> capnp::Result<()> {
        self.services.authorize().await?;
        let profile = self
            .services
            .repo
            .identity_profile(&self.account)
            .await
            .map_err(error)?;
        self.services.authorize().await?;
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
