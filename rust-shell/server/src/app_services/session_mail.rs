use super::{error, Services};
use crate::sandstorm_capnp::email_capnp::{email_address, email_message, email_send_port};
use lettre::{
    address::Envelope,
    message::{
        header::{self, Header, HeaderName, HeaderValue},
        Mailbox, MessageBuilder, MultiPart, SinglePart, SinglePartBuilder,
    },
    Message,
};
use std::rc::Rc;

fn header_text(value: capnp::text::Reader<'_>) -> capnp::Result<&str> {
    let text = value.to_str()?;
    if text.chars().any(char::is_control) {
        return Err(error("Invalid email header"));
    }
    Ok(text)
}

fn mailbox(addr: email_address::Reader<'_>) -> capnp::Result<Mailbox> {
    let address = header_text(addr.get_address()?)?;
    if !crate::mail::valid_email(address) {
        return Err(error("Invalid e-mail address"));
    }
    let name = header_text(addr.get_name()?)?;
    Ok(Mailbox::new(
        (!name.is_empty()).then(|| name.to_owned()),
        address.parse().map_err(error)?,
    ))
}

// Apps supply the entire disposition, including optional filename parameters.
#[derive(Clone)]
struct Disposition(String);
impl Header for Disposition {
    fn name() -> HeaderName {
        header::ContentDisposition::name()
    }
    fn parse(s: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self(s.to_owned()))
    }
    fn display(&self) -> HeaderValue {
        HeaderValue::new(Self::name(), self.0.clone())
    }
}

fn bracket(id: &str) -> String {
    format!(
        "<{}>",
        id.trim().trim_start_matches('<').trim_end_matches('>')
    )
}

fn ids(list: capnp::text_list::Reader<'_>) -> capnp::Result<String> {
    let mut result = Vec::new();
    for item in list {
        result.extend(header_text(item?)?.split_whitespace().map(bracket));
    }
    Ok(result.join(" "))
}

fn headers(email: email_message::Reader<'_>, grain: &str) -> capnp::Result<MessageBuilder> {
    let grain_address: lettre::Address = grain.parse().map_err(error)?;
    let from = if email.has_from() {
        mailbox(email.get_from()?)?
    } else {
        Mailbox::new(None, grain_address.clone())
    };
    let mut builder = Message::builder()
        .from(from)
        .subject(header_text(email.get_subject()?)?);
    let mut recipients = Vec::new();
    for (list, add) in [
        (
            email.get_to()?,
            lettre::message::MessageBuilder::to as fn(_, _) -> _,
        ),
        (email.get_cc()?, lettre::message::MessageBuilder::cc),
        (email.get_bcc()?, lettre::message::MessageBuilder::bcc),
    ] {
        for addr in list {
            let recipient = mailbox(addr)?;
            recipients.push(recipient.email.clone());
            builder = add(builder, recipient);
        }
    }
    builder = builder.envelope(Envelope::new(Some(grain_address), recipients).map_err(error)?);
    if email.has_reply_to() {
        builder = builder.reply_to(mailbox(email.get_reply_to()?)?);
    }
    if email.get_date() != 0 {
        let date = chrono::DateTime::from_timestamp_nanos(email.get_date()).to_rfc2822();
        builder = builder.raw_header(HeaderValue::new(header::Date::name(), date));
    }
    let id = header_text(email.get_message_id()?)?;
    builder = builder.message_id((!id.trim().is_empty()).then(|| bracket(id)));
    let references = ids(email.get_references()?)?;
    if !references.is_empty() {
        builder = builder.references(references);
    }
    let reply = ids(email.get_in_reply_to()?)?;
    if !reply.is_empty() {
        builder = builder.in_reply_to(reply);
    }

    Ok(builder)
}

struct Attachment {
    part: SinglePartBuilder,
    content: Vec<u8>,
    related: bool,
}

struct Content {
    text: String,
    html: String,
    attachments: Vec<Attachment>,
}

enum Body {
    Single(SinglePart),
    Multi(MultiPart),
}

impl Body {
    fn nest(self, parent: lettre::message::MultiPartBuilder) -> MultiPart {
        match self {
            Self::Single(part) => parent.singlepart(part),
            Self::Multi(part) => parent.multipart(part),
        }
    }
}

impl Content {
    fn read(email: email_message::Reader<'_>) -> capnp::Result<Self> {
        let text = email.get_text()?.to_string()?;
        let html = email.get_html()?.to_string()?;
        let mut attachments = Vec::new();
        for file in email.get_attachments()? {
            let ty = header_text(file.get_content_type()?)?;
            let ty = if ty.is_empty() {
                "application/octet-stream"
            } else {
                ty
            };
            let cid = header_text(file.get_content_id()?)?;
            let explicit = header_text(file.get_content_disposition()?)?;
            let disposition = if !explicit.is_empty() {
                explicit
            } else if (!cid.is_empty() && ty.to_ascii_lowercase().starts_with("image/"))
                || ty.eq_ignore_ascii_case("message/rfc822")
            {
                "inline"
            } else {
                "attachment"
            };
            let mut part = SinglePart::builder()
                .content_type(ty.parse().map_err(error)?)
                .header(Disposition(disposition.into()));
            if !cid.is_empty() {
                part = part.header(header::ContentId::from(bracket(cid)));
            }
            attachments.push(Attachment {
                part,
                content: file.get_content()?.to_vec(),
                related: !html.is_empty() && !cid.is_empty(),
            });
        }
        Ok(Self {
            text,
            html,
            attachments,
        })
    }

    fn build(self, headers: MessageBuilder) -> capnp::Result<Message> {
        let mut inline = Vec::new();
        let mut files = Vec::new();
        for a in self.attachments {
            let part = a.part.body(a.content);
            if a.related {
                inline.push(part);
            } else {
                files.push(part);
            }
        }
        let mut body = if self.html.is_empty() {
            Body::Single(SinglePart::plain(self.text))
        } else {
            let mut html = Body::Single(SinglePart::html(self.html));
            if !inline.is_empty() {
                html = Body::Multi(
                    inline
                        .into_iter()
                        .fold(html.nest(MultiPart::related()), MultiPart::singlepart),
                );
            }
            if self.text.is_empty() {
                html
            } else {
                let alternatives =
                    MultiPart::alternative().singlepart(SinglePart::plain(self.text));
                Body::Multi(match html {
                    Body::Single(p) => alternatives.singlepart(p),
                    Body::Multi(p) => alternatives.multipart(p),
                })
            }
        };
        if !files.is_empty() {
            body = Body::Multi(
                files
                    .into_iter()
                    .fold(body.nest(MultiPart::mixed()), MultiPart::singlepart),
            );
        }
        match body {
            Body::Single(p) => headers.singlepart(p),
            Body::Multi(p) => headers.multipart(p),
        }
        .map_err(error)
    }
}

impl email_send_port::Server for Services {
    async fn send(
        self: Rc<Self>,
        params: email_send_port::SendParams,
        _: email_send_port::SendResults,
    ) -> capnp::Result<()> {
        send(self.as_ref(), params).await
    }
}

pub(crate) trait MailAuthority {
    fn repository(&self) -> &crate::repository::Repository;
    fn grain(&self) -> &crate::repository::GrainStart;
    async fn check(&self) -> capnp::Result<()>;
    fn mail_origin(&self) -> crate::repository::MailOrigin<'_>;
}

impl MailAuthority for Services {
    fn repository(&self) -> &crate::repository::Repository {
        &self.repo
    }
    fn grain(&self) -> &crate::repository::GrainStart {
        &self.launch.start
    }
    fn mail_origin(&self) -> crate::repository::MailOrigin<'_> {
        crate::repository::MailOrigin::Session {
            id: &self.id,
            launch: &self.launch,
            info: &self.info,
            mask: &self.mask,
        }
    }
    async fn check(&self) -> capnp::Result<()> {
        self.authorize().await
    }
}

pub(crate) async fn send(
    context: &impl MailAuthority,
    params: email_send_port::SendParams,
) -> capnp::Result<()> {
    context.check().await?;
    let email = params.get()?.get_email()?;
    let count: u64 = [email.get_to()?, email.get_cc()?, email.get_bcc()?]
        .iter()
        .map(|l| u64::from(l.len()))
        .sum();
    if count > 20 {
        return Err(error(
            "Sandstorm only allows you to send an e-mail to 20 recipients at a time.",
        ));
    }
    let (id, host) = context
        .repository()
        .grain_mailbox(context.grain())
        .await
        .map_err(error)?;
    let grain = format!("{id}@{host}");
    let from = email.get_from()?.get_address()?.to_str()?.to_owned();
    let owner_sender = email.has_from() && from != grain;
    let headers = headers(email, &grain)?;
    let content = Content::read(email)?;
    drop(params);
    let (envelope, raw) = tokio::task::spawn_blocking(move || {
        let message = content.build(headers)?;
        Ok::<_, capnp::Error>((message.envelope().clone(), message.formatted()))
    })
    .await
    .map_err(error)??;
    let settings = context
        .repository()
        .grain_mail_settings()
        .await
        .map_err(error)?;
    let transport =
        crate::mail::prepare_grain_transport(settings.clone()).map_err(|(_, msg)| error(msg))?;
    context
        .repository()
        .charge_grain_mail(
            context.grain(),
            &id,
            owner_sender.then_some(from.as_str()),
            context.mail_origin(),
            &settings,
        )
        .await
        .map_err(error)?;
    crate::mail::send_grain(&transport, &envelope, &raw)
        .await
        .map_err(|(_, msg)| error(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_sender_uses_grain_envelope_and_keeps_blind_recipients_private() {
        let mut msg = capnp::message::Builder::new_default();
        let mut email = msg.init_root::<email_message::Builder>();
        email
            .reborrow()
            .init_from()
            .set_address("owner@example.test");
        email
            .reborrow()
            .init_bcc(1)
            .get(0)
            .set_address("hidden@example.test");
        email.set_text("plain");
        email.set_html("<p>html</p>");
        email.set_message_id("one@example.test");
        email
            .reborrow()
            .init_references(1)
            .set(0, "earlier@example.test");
        let mut parts = email.reborrow().init_attachments(2);
        let mut logo = parts.reborrow().get(0);
        logo.set_content_type("image/png");
        logo.set_content_id("logo");
        parts.get(1).set_content_type("application/pdf");
        email.set_date(-1_000_000_000);
        let email = email.into_reader();
        let mail = Content::read(email)
            .unwrap()
            .build(headers(email, "grain@example.test").unwrap())
            .unwrap();
        assert_eq!(
            mail.envelope().from().unwrap().to_string(),
            "grain@example.test"
        );
        assert_eq!(mail.envelope().to()[0].to_string(), "hidden@example.test");
        let wire = String::from_utf8(mail.formatted()).unwrap();
        assert!(wire.contains("From: owner@example.test"));
        assert!(!wire.contains("hidden@example.test"));
        assert!(wire.contains("multipart/alternative"));
        assert!(wire.contains("1969"));
        assert!(wire.contains("multipart/mixed"));
        assert!(wire.contains("multipart/related"));
        assert!(wire.contains("Content-Disposition: inline"));
        assert!(wire.contains("References: <earlier@example.test>"));
        assert!(wire.contains("<one@example.test>"));
    }
}
