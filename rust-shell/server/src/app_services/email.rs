use super::{error, Services};
use crate::repository::{EmailCapability, EmailVerifier, Repository};
use crate::sandstorm_capnp::{
    email_capnp::{email_verifier, verified_email},
    email_impl_capnp::{persistent_email_verifier, persistent_verified_email},
    supervisor_capnp::system_persistent,
};
use crate::sandstorm_capnp::{persistent_capnp::persistent, supervisor_capnp::api_token_owner};
use mongodb::bson::Document;
use std::{rc::Rc, sync::Arc};

struct EmailGrant<T> {
    kind: T,
    repo: Arc<Repository>,
    session: Option<Rc<Services>>,
    template: Document,
}

pub(crate) fn client(
    repo: Arc<Repository>,
    session: Option<Rc<Services>>,
    kind: EmailCapability,
    template: Document,
) -> capnp::capability::Client {
    match kind {
        EmailCapability::Proof => {
            let proof: persistent_verified_email::Client = capnp_rpc::new_client(EmailGrant {
                kind: (),
                repo,
                session,
                template,
            });
            proof.client
        }
        EmailCapability::Verifier(kind) => {
            let verifier: persistent_email_verifier::Client = capnp_rpc::new_client(EmailGrant {
                kind,
                repo,
                session,
                template,
            });
            verifier.client
        }
    }
}
impl<T> EmailGrant<T> {
    async fn authorize_session(&self) -> capnp::Result<()> {
        if let Some(session) = &self.session {
            session.authorize().await?;
        }
        Ok(())
    }
}
// VerifiedEmail is an opaque proof. Only an EmailVerifier may disclose the address.
impl verified_email::Server for EmailGrant<()> {}
impl persistent_verified_email::Server for EmailGrant<()> {}
impl<T: 'static> system_persistent::Server for EmailGrant<T> {}
impl<T: 'static> persistent::Server<capnp::data::Owned, api_token_owner::Owned> for EmailGrant<T> {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        self.authorize_session().await?;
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

impl persistent_email_verifier::Server for EmailGrant<EmailVerifier> {}
impl email_verifier::Server for EmailGrant<EmailVerifier> {
    async fn get_id(
        self: Rc<Self>,
        _: email_verifier::GetIdParams,
        mut results: email_verifier::GetIdResults,
    ) -> capnp::Result<()> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        self.authorize_session().await?;
        self.repo
            .check_powerbox_grant(&self.template)
            .await
            .map_err(error)?;
        let id = STANDARD
            .decode(&self.kind.id)
            .map_err(|_| error("Invalid stored verifier ID"))?;
        results.get().set_id(&id);
        Ok(())
    }
    async fn verify_email(
        self: Rc<Self>,
        params: email_verifier::VerifyEmailParams,
        mut results: email_verifier::VerifyEmailResults,
    ) -> capnp::Result<()> {
        self.authorize_session().await?;
        self.repo
            .check_powerbox_grant(&self.template)
            .await
            .map_err(error)?;
        let params = params.get()?;
        let tab = params
            .get_tab_id()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let proof = params.get_verification()?;
        let proof: persistent::Client<capnp::data::Owned, api_token_owner::Owned> =
            capnp::capability::FromClientHook::new(proof.client.hook);
        let mut save = proof.save_request();
        let stage = crate::powerbox::nonce()?;
        save.get()
            .init_seal_for()
            .init_client_powerbox_offer()
            .set_session_id(&stage);
        let response = save.send().promise.await?;
        let token = std::str::from_utf8(response.get()?.get_sturdy_ref()?)
            .map_err(|_| error("Invalid verification proof"))?;
        let address = self
            .repo
            .verify_email_proof(
                &self.template,
                &stage,
                token,
                &tab,
                self.kind.restricted.then_some(self.kind.id.as_str()),
            )
            .await
            .map_err(error)?;
        self.authorize_session().await?;
        results.get().set_address(&address);
        Ok(())
    }
}
