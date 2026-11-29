use super::{error, Services};
use crate::repository::{Claim, PowerboxDelivery};
use crate::sandstorm_capnp::{
    grain_capnp::{session_context, ui_view},
    persistent_capnp::persistent,
    powerbox_capnp::powerbox_descriptor,
    supervisor_capnp::{api_token_owner, claim_persistence},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use capnp::{any_pointer, primitive_list, traits::HasTypeId};
use std::rc::Rc;

use crate::sandstorm_capnp::{
    email_capnp::verified_email, email_impl_capnp::persistent_verified_email,
    supervisor_capnp::system_persistent,
};

struct VerifiedEmail {
    services: Rc<Services>,
    template: mongodb::bson::Document,
}

// VerifiedEmail is an opaque proof. Only an EmailVerifier may disclose the address.
impl verified_email::Server for VerifiedEmail {}
impl persistent_verified_email::Server for VerifiedEmail {}
impl system_persistent::Server for VerifiedEmail {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for VerifiedEmail {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        self.services.authorize().await?;
        let params = params.get()?;
        if !params.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .services
            .repo
            .save_powerbox_grant(self.template.clone(), params.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(token.as_bytes())
    }
}

struct ClaimPersistence {
    repo: std::sync::Arc<crate::repository::Repository>,
    template: mongodb::bson::Document,
}
impl claim_persistence::Server for ClaimPersistence {
    async fn save(
        self: Rc<Self>,
        params: claim_persistence::SaveParams,
        mut results: claim_persistence::SaveResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        if !params.has_owner() {
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .repo
            .save_claimed_object(
                &self.template,
                params.get_owner()?,
                params.get_requirements()?,
            )
            .await
            .map_err(error)?;
        results.get().set_token(token.as_bytes());
        Ok(())
    }
}

impl Services {
    async fn require_powerbox_permissions(&self, required: &[bool]) -> capnp::Result<()> {
        self.authorize().await?;
        if required
            .iter()
            .enumerate()
            .any(|(i, bit)| *bit && !self.mask.get(i).copied().unwrap_or(false))
        {
            return Err(error("Missing permissions for this Powerbox request"));
        }
        Ok(())
    }

    async fn offer_or_fulfill(
        &self,
        fulfill: bool,
        cap: any_pointer::Reader<'_>,
        bits: primitive_list::Reader<'_, bool>,
        descriptor: powerbox_descriptor::Reader<'_>,
    ) -> capnp::Result<()> {
        let required: Vec<_> = bits.iter().collect();
        self.require_powerbox_permissions(&required).await?;
        let requester = self
            .launch
            .request
            .as_ref()
            .filter(|_| fulfill)
            .map(|p| p.requesting_session.as_str());
        let tags = descriptor.get_tags()?;
        let view = tags.len() == 1 && tags.get(0).get_id() == ui_view::Client::TYPE_ID;
        let title = if view {
            let title = tags
                .get(0)
                .get_value()
                .get_as::<ui_view::powerbox_tag::Reader>()?
                .get_title()?
                .to_str()?;
            if title.is_empty() {
                return Err(error("A UiView offer needs a title"));
            }
            Some(title)
        } else {
            None
        };
        let delivery = if let Some(requester) = requester {
            let mut msg = capnp::message::Builder::new_default();
            msg.set_root(descriptor)?;
            let mut bytes = Vec::new();
            capnp::serialize_packed::write_message(&mut bytes, &msg)?;
            PowerboxDelivery::Fulfill {
                requester,
                descriptor: STANDARD.encode(bytes),
            }
        } else if let Some(title) = title {
            if self.launch.identity.is_some() {
                PowerboxDelivery::SaveView(title)
            } else {
                PowerboxDelivery::OfferView
            }
        } else {
            PowerboxDelivery::Offer
        };
        // The app controls the capability and therefore also the result of save.
        // Bind this specific call to the Mongo token it actually created.
        let stage = crate::powerbox::nonce()?;
        let capability = cap
            .get_as_capability::<persistent::Client<capnp::data::Owned, api_token_owner::Owned>>(
            )?;
        let mut save = capability.save_request();
        save.get()
            .init_seal_for()
            .init_client_powerbox_offer()
            .set_session_id(&stage);
        let saved = save.send().promise.await?;
        let token = std::str::from_utf8(saved.get()?.get_sturdy_ref()?)
            .map_err(|_| error("Invalid Powerbox token"))?;
        self.require_powerbox_permissions(&required).await?;
        self.repo
            .publish_powerbox(
                &self.id,
                &stage,
                token,
                self.launch.powerbox_requirement(&required),
                delivery,
            )
            .await
            .map_err(error)
    }
}

impl session_context::Server for Services {
    async fn offer(
        self: Rc<Self>,
        params: session_context::OfferParams,
        _: session_context::OfferResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.offer_or_fulfill(
            false,
            p.get_cap(),
            p.get_required_permissions()?,
            p.get_descriptor()?,
        )
        .await
    }
    async fn fulfill_request(
        self: Rc<Self>,
        params: session_context::FulfillRequestParams,
        _: session_context::FulfillRequestResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.offer_or_fulfill(
            true,
            p.get_cap(),
            p.get_required_permissions()?,
            p.get_descriptor()?,
        )
        .await
    }
    async fn claim_request(
        self: Rc<Self>,
        params: session_context::ClaimRequestParams,
        mut results: session_context::ClaimRequestResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let required = p.get_required_permissions()?;
        let bits: Vec<_> = required.iter().collect();
        self.require_powerbox_permissions(&bits).await?;
        let token = p.get_request_token()?.to_str()?;
        let claim = self
            .repo
            .claim_powerbox(
                &self.id,
                &self.launch.start.grain,
                token,
                &self.launch.powerbox_requirement(&bits),
            )
            .await
            .map_err(error)?;
        let capability = match claim {
            Claim::Identity(grant) => self.identity(grant).client,
            Claim::VerifiedEmail { template } => {
                let proof: persistent_verified_email::Client =
                    capnp_rpc::new_client(VerifiedEmail {
                        services: self.clone(),
                        template,
                    });
                proof.client
            }
            Claim::Platform { snapshot } => {
                let mut request = self.legacy.materialize_powerbox_driver_request();
                request.get().set_request_token(token);
                request.get().set_snapshot(&snapshot);
                capnp::capability::Client {
                    hook: request.send().pipeline.get_cap().as_cap(),
                }
            }
            Claim::Supervisor {
                bytes,
                provider,
                template,
            } => {
                let supervisor = match &provider {
                    Some(provider) => self.backend.supervisor(provider)?,
                    None => self.supervisor.clone(),
                };
                let mut restore = supervisor.restore_request();
                let mut input = bytes.as_slice();
                let message =
                    capnp::serialize::read_message(&mut input, crate::transport::options())?;
                if !input.is_empty() {
                    return Err(error("Invalid stored app reference"));
                }
                restore
                    .get()
                    .init_ref()
                    .init_app_ref()
                    .set_as::<any_pointer::Owned>(message.get_root::<any_pointer::Reader>()?)?;
                restore
                    .get()
                    .set_claim_persistence(capnp_rpc::new_client(ClaimPersistence {
                        repo: self.repo.clone(),
                        template,
                    }));
                let restored = restore.send().promise.await?;
                let cap = restored.get()?.get_cap().get_as_capability::<crate::sandstorm_capnp::supervisor_capnp::system_persistent::Client>()?;
                let mut wrap = cap.add_requirements_request();
                self.launch.write_powerbox_requirement(
                    &bits,
                    wrap.get()
                        .init_requirements(1)
                        .get(0)
                        .init_permissions_held(),
                );
                // This observer lives with this membrane. Session revocation closes the
                // shared backend connection, releasing every claim's revocation handle.
                wrap.get()
                    .set_observer(crate::app_router::Observer::for_claim());
                let wrapped = wrap.send().promise.await?;
                wrapped.get()?.get_cap()?.client
            }
        };
        self.require_powerbox_permissions(&bits).await?;
        results.get().get_cap().set_as_capability(capability.hook);
        Ok(())
    }
}
