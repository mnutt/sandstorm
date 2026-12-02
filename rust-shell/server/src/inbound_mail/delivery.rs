use crate::{
    app_services::session_mail::{self, MailAuthority},
    backend::Backend,
    repository::{inbound_mail::Job, GrainStart, Repository},
    sandstorm_capnp::{
        email_capnp::{email_address, email_message, email_send_port},
        grain_capnp::{session_context, ui_session},
        hack_session_capnp::{hack_email_session, hack_session_context},
    },
};
use capnp::traits::HasTypeId;
use std::{rc::Rc, sync::Arc};

fn error(e: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(e.to_string())
}

struct Context {
    repo: Arc<Repository>,
    grain: GrainStart,
    public_id: String,
    // Old HTTP bridges keep this context for later replies. Release the backend
    // connection when the app drops its last reference or disconnects.
    _live: tokio::sync::oneshot::Sender<()>,
}

impl MailAuthority for Context {
    fn mail_origin(&self) -> crate::repository::MailOrigin<'_> {
        crate::repository::MailOrigin::Mailbox(&self.public_id)
    }
    fn repository(&self) -> &Repository {
        &self.repo
    }
    fn grain(&self) -> &GrainStart {
        &self.grain
    }
    async fn check(&self) -> capnp::Result<()> {
        let current = self
            .repo
            .mailbox_grain(&self.public_id)
            .await
            .map_err(error)?;
        if current.0 != self.grain.grain || current.1 != self.grain.owner {
            return Err(error("Grain mailbox unavailable"));
        }
        Ok(())
    }
}
impl session_context::Server for Context {}
impl hack_session_context::Server for Context {
    async fn get_public_id(
        self: Rc<Self>,
        _: hack_session_context::GetPublicIdParams,
        mut results: hack_session_context::GetPublicIdResults,
    ) -> capnp::Result<()> {
        self.check().await?;
        let (id, host, url, demo) = self
            .repo
            .grain_public_id(&self.grain)
            .await
            .map_err(error)?;
        let mut out = results.get();
        out.set_public_id(id);
        out.set_hostname(host);
        out.set_auto_url(url);
        out.set_is_demo_user(demo);
        Ok(())
    }
    async fn get_user_address(
        self: Rc<Self>,
        _: hack_session_context::GetUserAddressParams,
        mut results: hack_session_context::GetUserAddressResults,
    ) -> capnp::Result<()> {
        self.check().await?;
        let (name, email) = self
            .repo
            .grain_owner_address(&self.grain)
            .await
            .map_err(error)?;
        self.check().await?;
        let mut out = results.get();
        out.set_name(name);
        if let Some(email) = email {
            out.set_address(email.email);
        }
        Ok(())
    }
}
impl email_send_port::Server for Context {
    async fn send(
        self: Rc<Self>,
        params: email_send_port::SendParams,
        _: email_send_port::SendResults,
    ) -> capnp::Result<()> {
        session_mail::send(self.as_ref(), params).await
    }
}

pub(super) async fn deliver(
    repo: Arc<Repository>,
    backend: &Backend,
    job: &Job,
    mut encoded: &[u8],
) -> capnp::Result<()> {
    let public_id = &job.public_id;
    let grain = repo.published_grain(public_id).await.map_err(error)?;
    if grain.grain != job.grain_id || grain.owner != job.owner_id {
        return Err(error("Grain mailbox changed"));
    }
    let (live, released) = tokio::sync::oneshot::channel();
    let (acknowledged, outcome) = tokio::sync::oneshot::channel();
    let connection = backend.connect().await.map_err(error)?.bind_session(async {
        // An unsuccessful or canceled delivery cuts off its outstanding calls.
        // After success the app can retain the context for subsequent replies.
        tokio::select! {
            _ = released => {},
            Err(_) = outcome => {},
        }
    });
    let supervisor = connection.supervisor(&grain)?;
    let view = supervisor
        .get_main_view_request()
        .send()
        .pipeline
        .get_view();
    let context = Rc::new(Context {
        repo,
        grain,
        public_id: public_id.to_owned(),
        _live: live,
    });
    let ctx: hack_session_context::Client = capnp_rpc::new_client_from_rc(context.clone());
    let mut request = view.new_session_request();
    let mut params = request.get();
    params.set_session_type(hack_email_session::Client::TYPE_ID);
    params.set_context(session_context::Client { client: ctx.client });
    params.reborrow().init_user_info();
    params
        .init_session_params()
        .init_as::<email_address::Builder>();
    let ui_session::Client { client } = request.send().promise.await?.get()?.get_session()?;
    if !context
        .repo
        .publisher_current(public_id, &context.grain)
        .await
        .map_err(error)?
    {
        return Err(error("Grain mailbox changed"));
    }
    let port = email_send_port::Client { client };
    let mut send = port.send_request();
    let message =
        capnp::serialize::read_message_from_flat_slice(&mut encoded, crate::transport::options())?;
    send.get()
        .set_email(message.get_root::<email_message::Reader>()?)?;
    if !context
        .repo
        .inbound_mail_lease_current(job)
        .await
        .map_err(error)?
    {
        return Err(error("Mail delivery lease expired"));
    }
    send.send().promise.await?;
    let _ = acknowledged.send(());
    drop(context);
    Ok(())
}
