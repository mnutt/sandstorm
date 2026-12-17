//! Convert the SMTP envelope and MIME message into the app-facing EmailMessage.
use crate::sandstorm_capnp::email_capnp::{email_address, email_message};
use mail_parser::{AddressList, Mailbox, MessageParser, TextList};
use mailin::{response, Response};
use std::borrow::Cow;

fn set_address(mut out: email_address::Builder<'_>, mailbox: Mailbox<'_>) {
    out.set_address(mailbox.address().unwrap_or_default());
    if let Some(name) = mailbox.name() {
        out.set_name(name);
    }
}

fn length(n: usize) -> Result<u32, Response> {
    n.try_into().map_err(|_| response::NO_STORAGE)
}

// A mixed message can contain several inline parts in each representation.
// Keep the common single-part case borrowed from the parser.
fn join_bodies<'a>(mut parts: impl Iterator<Item = Cow<'a, str>>) -> Option<Cow<'a, str>> {
    let mut body = parts.next()?;
    for part in parts {
        let text = body.to_mut();
        text.push('\n');
        text.push_str(&part);
    }
    Some(body)
}

// Produce ordinary bytes on a blocking worker so MIME decoding never stalls the RPC executor.
pub(super) fn encode(raw: &[u8], sender: &str, host: &str) -> Result<Vec<u8>, Response> {
    encode_with_limit(raw, sender, host, super::queue::MAX_BYTES)
}

fn encode_with_limit(
    raw: &[u8],
    sender: &str,
    host: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, Response> {
    let mail = MessageParser::default()
        .parse(raw)
        .ok_or(response::TRANSACTION_FAILED)?;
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
        out.set_message_id(format!(
            "{}@{host}",
            crate::powerbox::nonce().map_err(|_| response::INTERNAL_ERROR)?
        ));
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
    if let Some(text) = join_bodies(mail.text_bodies()) {
        out.set_text(text.as_ref());
    }
    if let Some(html) = join_bodies(mail.html_bodies()) {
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
    if capnp::serialize::compute_serialized_size_in_words(&message) > max_bytes / 8 {
        return Err(response::NO_STORAGE);
    }
    Ok(capnp::serialize::write_message_to_words(&message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_message_fits_with_room_for_the_rpc_envelope() {
        let raw = b"Message-ID: <m@test>\r\nSubject: test\r\n\r\nhello";
        let size = encode(raw, "", "localhost").unwrap().len();
        assert!(encode_with_limit(raw, "", "localhost", size).is_ok());
        assert_eq!(
            encode_with_limit(raw, "", "localhost", size - 1).unwrap_err(),
            response::NO_STORAGE
        );
        assert_eq!(
            encode(&[], "", "localhost").unwrap_err(),
            response::TRANSACTION_FAILED
        );
    }

    #[test]
    fn mixed_sections_survive_in_both_representations() {
        let raw = concat!(
            "From: owner@example.test\r\n",
            "Content-Type: multipart/mixed; boundary=mixed\r\n\r\n",
            "--mixed\r\nContent-Type: multipart/alternative; boundary=one\r\n\r\n",
            "--one\r\nContent-Type: text/plain\r\n\r\nfirst\r\n",
            "--one\r\nContent-Type: text/html\r\n\r\n<p>first</p>\r\n--one--\r\n",
            "--mixed\r\nContent-Type: text/plain\r\n",
            "Content-Disposition: attachment; filename=note.txt\r\n\r\nseparate\r\n",
            "--mixed\r\nContent-Type: multipart/alternative; boundary=two\r\n\r\n",
            "--two\r\nContent-Type: text/plain\r\n\r\nsecond\r\n",
            "--two\r\nContent-Type: text/html\r\n\r\n<p>second</p>\r\n--two--\r\n",
            "--mixed--\r\n",
        );
        let encoded = encode(raw.as_bytes(), "", "example.test").unwrap();
        let message = capnp::serialize::read_message_from_flat_slice(
            &mut encoded.as_slice(),
            crate::transport::options(),
        )
        .unwrap();
        let mail = message.get_root::<email_message::Reader>().unwrap();
        assert_eq!(mail.get_text().unwrap().to_str().unwrap(), "first\nsecond");
        assert_eq!(
            mail.get_html().unwrap().to_str().unwrap(),
            "<p>first</p>\n<p>second</p>"
        );
        let attachments = mail.get_attachments().unwrap();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments.get(0).get_content().unwrap(), b"separate");
    }
}
