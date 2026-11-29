use super::{error, Services};
use crate::repository::{Claim, PowerboxDelivery};
use crate::sandstorm_capnp::{
    grain_capnp::{session_context, ui_view},
    persistent_capnp::persistent,
    powerbox_capnp::powerbox_descriptor,
    supervisor_capnp::api_token_owner,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use capnp::{any_pointer, primitive_list, traits::HasTypeId};
use std::rc::Rc;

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
            Claim::Platform { snapshot, identity } => {
                let mut request = self.legacy.materialize_powerbox_driver_request();
                request.get().set_request_token(token);
                request.get().set_snapshot(&snapshot);
                let remote = capnp::capability::Client {
                    hook: request.send().pipeline.get_cap().as_cap(),
                };
                match identity {
                    Some(account) => self.claimed_identity(account, remote).client,
                    None => remote,
                }
            }
            Claim::Supervisor { bytes, provider } => {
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
                restore.get().set_parent_token(token.as_bytes());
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
                let observer = self
                    .observer
                    .upgrade()
                    .ok_or_else(|| error("Grain session ended"))?;
                wrap.get()
                    .set_observer(capnp_rpc::new_client_from_rc(observer));
                let wrapped = wrap.send().promise.await?;
                wrapped.get()?.get_cap()?.client
            }
        };
        self.require_powerbox_permissions(&bits).await?;
        results.get().get_cap().set_as_capability(capability.hook);
        Ok(())
    }
}
