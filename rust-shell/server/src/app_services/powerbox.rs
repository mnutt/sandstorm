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

struct ClaimPersistence {
    provider: String,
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

    async fn save_derived(
        self: Rc<Self>,
        params: claim_persistence::SaveDerivedParams,
        mut results: claim_persistence::SaveDerivedResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        if !params.has_owner() {
            return Err(error("A saved capability requires an owner"));
        }
        let token = self
            .repo
            .save_derived_object(
                &self.template,
                &self.provider,
                params.get_object_id(),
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
        if self.launch.parent.is_none() {
            return Err(error("API sessions cannot use the Powerbox"));
        }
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
            return Err(error("Generic Powerbox offers are unsupported"));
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
    async fn activity(
        self: Rc<Self>,
        params: session_context::ActivityParams,
        _: session_context::ActivityResults,
    ) -> capnp::Result<()> {
        self.record_activity(params.get()?.get_event()?).await
    }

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
        let requirement = self.launch.powerbox_requirement(&bits);
        let claim = self
            .repo
            .claim_powerbox(&self.id, &self.launch.start.grain, token, &requirement)
            .await
            .map_err(error)?;
        let capability = match &claim {
            Claim::Identity(grant) => self.identity(grant.clone()).client,
            Claim::Email(kind, template) => super::email::client(
                self.repo.clone(),
                Some(self.clone()),
                kind.clone(),
                template.clone(),
            ),
            Claim::View { template } => {
                super::view::client(self.repo.clone(), Some(self.clone()), template.clone())
            }
            Claim::Network { kind, template } => {
                super::network::client(
                    self.repo.clone(),
                    template.clone(),
                    *kind,
                    Some(self.clone()),
                )
                .await?
            }
            Claim::Http(grant) => {
                super::http::client(self.repo.clone(), Some(self.clone()), grant.clone())
            }
            Claim::NotificationHandle(template) => {
                let handle = self
                    .backend
                    .admit_notification_handle(
                        &self.id,
                        &self.launch.start.grain,
                        token,
                        &requirement,
                        template,
                    )
                    .await?;
                results.get().get_cap().set_as_capability(handle.hook);
                return Ok(());
            }
            Claim::Platform { snapshot } => {
                let mut request = self.legacy.materialize_powerbox_driver_request();
                request.get().set_request_token(token);
                request.get().set_snapshot(snapshot);
                request
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cap()
                    .get_as_capability()?
            }
            Claim::Supervisor {
                bytes,
                provider,
                template,
            } => {
                let supervisor = match provider {
                    Some(provider) => self.backend.supervisor(provider)?,
                    None => self.supervisor.clone(),
                };
                let grain = provider
                    .as_ref()
                    .unwrap_or(&self.launch.start)
                    .grain
                    .as_str();
                let revoked = self
                    .repo
                    .prepare_object_watch(template, grain, None)
                    .await
                    .map_err(error)?;
                let (observer, lost) = crate::app_router::Observer::for_claim(revoked);
                let open = async {
                    let cap = restore_object(
                        supervisor,
                        bytes,
                        self.repo.clone(),
                        grain,
                        template.clone(),
                    )
                    .await?;
                    let mut wrap = cap.add_requirements_request();
                    self.launch.write_powerbox_requirement(
                        &bits,
                        wrap.get()
                            .init_requirements(1)
                            .get(0)
                            .init_permissions_held(),
                    );
                    wrap.get().set_observer(observer);
                    Ok::<_, capnp::Error>(wrap.send().promise.await?.get()?.get_cap()?.client)
                };
                tokio::select! {
                    biased;
                    _ = lost => return Err(error("Powerbox object is no longer available")),
                    result = open => result?,
                }
            }
        };
        capability.when_resolved().await?;
        self.require_powerbox_permissions(&bits).await?;
        self.repo
            .admit_powerbox_claim(
                &self.id,
                &self.launch.start.grain,
                token,
                &requirement,
                &claim,
            )
            .await
            .map_err(error)?;
        results.get().get_cap().set_as_capability(capability.hook);
        Ok(())
    }
}

pub(crate) async fn restore_saved_object(
    repo: std::sync::Arc<crate::repository::Repository>,
    backend: &crate::backend::Backend,
    provider: &crate::repository::GrainStart,
    bytes: &[u8],
    parent: &str,
    scheduling_grain: Option<&str>,
) -> capnp::Result<(
    crate::sandstorm_capnp::supervisor_capnp::system_persistent::Client,
    crate::sandstorm_capnp::supervisor_capnp::supervisor::Client,
)> {
    let template = mongodb::bson::doc! {"parentToken": parent, "requirements":[]};
    let revoked = repo
        .prepare_object_watch(&template, &provider.grain, scheduling_grain)
        .await
        .map_err(error)?;
    let (observer, released) = crate::app_router::Observer::until_released();
    let connection = backend
        .connect()
        .await
        .map_err(|e| capnp::Error::disconnected(e.to_string()))?;
    let backend = connection.bind_session(async move {
        tokio::select! { _ = released => {}, _ = revoked => {} }
    });
    let supervisor = backend.supervisor(provider)?;
    let cap = restore_object(supervisor.clone(), bytes, repo, &provider.grain, template).await?;
    let mut wrap = cap.add_requirements_request();
    wrap.get()
        .init_requirements(1)
        .get(0)
        .set_token_valid(parent);
    wrap.get().set_observer(observer);
    Ok((wrap.send().promise.await?.get()?.get_cap()?, supervisor))
}

pub(crate) async fn restore_object(
    supervisor: crate::sandstorm_capnp::supervisor_capnp::supervisor::Client,
    bytes: &[u8],
    repo: std::sync::Arc<crate::repository::Repository>,
    provider: &str,
    template: mongodb::bson::Document,
) -> capnp::Result<crate::sandstorm_capnp::supervisor_capnp::system_persistent::Client> {
    let mut restore = supervisor.restore_request();
    let mut input = bytes;
    let message = capnp::serialize::read_message(&mut input, crate::transport::options())?;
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
            repo,
            template,
            provider: provider.into(),
        }));
    let restored = restore.send().promise.await?;
    if !restored.get()?.get_persists_claim_descendants() {
        return Err(error(
            "The provider supervisor needs to restart to restore this object",
        ));
    }
    restored
        .get()?
        .get_cap()
        .get_as_capability::<crate::sandstorm_capnp::supervisor_capnp::system_persistent::Client>()
}
