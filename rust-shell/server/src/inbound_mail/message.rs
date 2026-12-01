//! Convert the SMTP envelope and MIME message into the app-facing EmailMessage.
use crate::sandstorm_capnp::email_capnp::{email_address, email_message};
use mail_parser::{AddressList, Mailbox, MessageParser, TextList};

fn set_address(mut out: email_address::Builder<'_>, mailbox: Mailbox<'_>) {
    out.set_address(mailbox.address().unwrap_or_default());
    if let Some(name) = mailbox.name() {
        out.set_name(name);
    }
}

fn length(n: usize) -> capnp::Result<u32> {
    n.try_into()
        .map_err(|_| capnp::Error::failed("Email exceeds the RPC representation".into()))
}

// Produce ordinary bytes on a blocking worker so MIME decoding never stalls the RPC executor.
pub(super) fn encode(raw: &[u8], sender: &str, host: &str) -> capnp::Result<Option<Vec<u8>>> {
    let mail = MessageParser::default()
        .parse(raw)
        .ok_or_else(|| capnp::Error::failed("Invalid email".into()))?;
    let mut message = capnp::message::Builder::new_default();
    let mut out = message.init_root::<email_message::Builder>();
    let date = mail
        .date()
        .map(|date| date.to_timestamp().saturating_mul(1_000_000_000))
        .unwrap_or_else(|| mongodb::bson::DateTime::now().timestamp_millis() * 1_000_000);
    out.set_date(date);
    if let Some(from) = mail.from().and_then(|list| list.first()) {
        set_address(out.reborrow().init_from(), from);
    } else {
        out.reborrow().init_from().set_address(sender);
    }
    if let Some(reply) = mail.reply_to().and_then(|list| list.first()) {
        set_address(out.reborrow().init_reply_to(), reply);
    }
    fn addresses(list: Option<AddressList<'_>>) -> Vec<Mailbox<'_>> {
        list.into_iter()
            .flat_map(|addrs| addrs.mailboxes())
            .collect()
    }
    for (i, list) in [mail.to(), mail.cc(), mail.bcc()].into_iter().enumerate() {
        let list = addresses(list);
        let n = length(list.len())?;
        let mut target = match i {
            0 => out.reborrow().init_to(n),
            1 => out.reborrow().init_cc(n),
            _ => out.reborrow().init_bcc(n),
        };
        for (i, addr) in list.into_iter().enumerate() {
            set_address(target.reborrow().get(i as u32), addr);
        }
    }
    if let Some(id) = mail.message_id() {
        out.set_message_id(format!("<{id}>"));
    } else {
        out.set_message_id(format!("{}@{host}", crate::powerbox::nonce()?));
    }
    for (reference, list) in [(true, mail.references()), (false, mail.in_reply_to())] {
        if let Some(list) = list {
            let ids = TextList::iter(&list);
            let n = length(ids.len())?;
            let mut target = if reference {
                out.reborrow().init_references(n)
            } else {
                out.reborrow().init_in_reply_to(n)
            };
            for (i, id) in ids.enumerate() {
                target.set(i as u32, format!("<{id}>"));
            }
        }
    }
    out.set_subject(mail.subject().unwrap_or_default());
    if let Some(text) = mail.body_text(0) {
        out.set_text(text.as_ref());
    }
    if let Some(html) = mail.body_html(0) {
        out.set_html(html.as_ref());
    }
    let mut attachments = out.init_attachments(length(mail.attachments().len())?);
    for (i, part) in mail.attachments().enumerate() {
        let mut file = attachments.reborrow().get(i as u32);
        let ty = part
            .content_type()
            .and_then(|t| t.subtype().map(|s| format!("{}/{s}", t.ctype())))
            .unwrap_or_else(|| "application/octet-stream".into());
        file.set_content_type(ty);
        let mut filename = String::new();
        for ch in part
            .attachment_name()
            .unwrap_or("attachment.bin")
            .chars()
            .filter(|c| !c.is_control())
        {
            if matches!(ch, '\\' | '"') {
                filename.push('\\');
            }
            filename.push(ch);
        }
        let kind = if part.content_disposition().is_some_and(|d| d.is_inline()) {
            "inline"
        } else {
            "attachment"
        };
        file.set_content_disposition(format!("{kind}; filename=\"{filename}\""));
        if let Some(id) = part.content_id() {
            file.set_content_id(format!("<{id}>"));
        }
        file.set_content(&part.decoded());
    }
    if capnp::serialize::compute_serialized_size_in_words(&message) > super::RPC_WORDS {
        return Ok(None);
    }
    Ok(Some(capnp::serialize::write_message_to_words(&message)))
}
