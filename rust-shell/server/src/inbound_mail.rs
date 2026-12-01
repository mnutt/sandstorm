//! The gateway terminates STARTTLS. This private socket receives plaintext SMTP.
mod delivery;
mod message;

use crate::{backend::Backend, repository::Repository};
use mailin::{response, Action, Handler, Response, SessionBuilder};
use std::{
    cell::RefCell, collections::BTreeSet, io, net::Ipv4Addr, rc::Rc, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

#[derive(Default)]
struct Envelope {
    sender: String,
    destinations: BTreeSet<String>,
}
struct Receiver(Rc<RefCell<Envelope>>);
impl Handler for Receiver {
    fn rcpt(&mut self, to: &str) -> Response {
        if to
            .split_once('@')
            .is_some_and(|(local, host)| !local.is_empty() && !host.is_empty())
        {
            response::OK
        } else {
            response::BAD_MAILBOX
        }
    }
    fn data_start(&mut self, _: &str, from: &str, _: bool, to: &[String]) -> Response {
        *self.0.borrow_mut() = Envelope {
            sender: from.to_owned(),
            destinations: to
                .iter()
                .filter_map(|s| s.split_once('@'))
                .map(|(local, _)| local.to_owned())
                .collect(),
        };
        response::OK
    }
}

async fn reply(stream: &mut UnixStream, response: &Response) -> io::Result<()> {
    let mut wire = Vec::new();
    response.write_to(&mut wire)?;
    stream.write_all(&wire).await
}

async fn read_line(
    reader: &mut BufReader<UnixStream>,
    line: &mut Vec<u8>,
    cap: u64,
) -> io::Result<usize> {
    line.clear();
    tokio::time::timeout(
        Duration::from_secs(60),
        reader.take(cap).read_until(b'\n', line),
    )
    .await?
}

// Spool DATA incrementally. Only the SMTP terminator and dot transparency depend
// on line boundaries; an unusually long MIME line need not fit in memory.
const RPC_WORDS: usize = capnp::message::DEFAULT_READER_OPTIONS
    .traversal_limit_in_words
    .unwrap();

async fn data(
    reader: &mut BufReader<UnixStream>,
    max_bytes: usize,
) -> io::Result<Option<std::fs::File>> {
    let mut bytes = 0usize;
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::from_std(tempfile::tempfile()?));
    let mut line = Vec::new();
    let mut at_start = true;
    loop {
        if read_line(reader, &mut line, 64 * 1024).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if at_start && line == b".\r\n" {
            break;
        }
        let skip = usize::from(at_start && line.first() == Some(&b'.'));
        bytes = bytes.saturating_add(line.len() - skip);
        if bytes <= max_bytes {
            file.write_all(&line[skip..]).await?;
        }
        at_start = line.ends_with(b"\n");
    }
    file.flush().await?;
    Ok(if bytes <= max_bytes {
        Some(file.into_inner().into_std().await)
    } else {
        None
    })
}

async fn received(
    repo: Arc<Repository>,
    backend: &Backend,
    host: String,
    envelope: Envelope,
    mut file: std::fs::File,
) -> capnp::Result<Response> {
    let encoded = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek};
        let mut raw = Vec::new();
        file.rewind()?;
        file.read_to_end(&mut raw)?;
        message::encode(&raw, &envelope.sender, &host)
    })
    .await
    .map_err(|e| capnp::Error::failed(e.to_string()))??;
    let Some(encoded) = encoded else {
        return Ok(response::NO_STORAGE);
    };
    // Each outbound Cap'n Proto request owns its message. Keep one encoded
    // payload in flight at a time, even for a large recipient list.
    let mut result = Ok(());
    for recipient in &envelope.destinations {
        if let Err(e) = delivery::deliver(repo.clone(), backend, recipient, &encoded).await {
            result = Err(e);
        }
    }
    result.map(|()| response::OK)
}

async fn connection(
    socket: UnixStream,
    repo: Arc<Repository>,
    backend: Backend,
    host: Rc<str>,
) -> io::Result<()> {
    let envelope = Rc::new(RefCell::new(Envelope::default()));
    let mut smtp = SessionBuilder::new(host.as_ref())
        .build(Ipv4Addr::LOCALHOST.into(), Receiver(envelope.clone()));
    let mut reader = BufReader::new(socket);
    reply(reader.get_mut(), &smtp.greeting()).await?;
    let mut line = Vec::new();
    let mut bounce = false;
    loop {
        if read_line(&mut reader, &mut line, 4097).await? == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            reply(reader.get_mut(), &response::TRANSACTION_FAILED).await?;
            return Ok(());
        }
        // mailin requires a nonempty reverse path. Preserve SMTP's null reverse
        // path for delivery notifications while using the same transaction state.
        let null_sender = line
            .get(..12)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"MAIL FROM:<>"));
        if null_sender {
            line.splice(11..11, b"postmaster".iter().copied());
        }
        let res = smtp.process(&line);
        if res.code == 250
            && line
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"MAIL "))
        {
            bounce = null_sender;
        }
        if res.code == 354 {
            let destinations = envelope.borrow().destinations.clone();
            let mut valid = true;
            for recipient in destinations {
                if repo.mailbox_grain(&recipient).await.is_err() {
                    valid = false;
                    break;
                }
            }
            if !valid {
                smtp.process(b".\r\n");
                reply(reader.get_mut(), &response::INTERNAL_ERROR).await?;
                continue;
            }
        }
        reply(reader.get_mut(), &res).await?;
        if res.action == Action::Close {
            return Ok(());
        }
        if res.code == 354 {
            let file = data(&mut reader, RPC_WORDS * 8).await?;
            smtp.process(b".\r\n");
            let Some(file) = file else {
                reply(reader.get_mut(), &response::NO_STORAGE).await?;
                continue;
            };
            let mut envelope = std::mem::take(&mut *envelope.borrow_mut());
            if bounce {
                envelope.sender.clear();
            }
            let result = received(repo.clone(), &backend, host.to_string(), envelope, file).await;
            let res = match result {
                Ok(ack) => ack,
                Err(e) => {
                    eprintln!("Rust shell inbound mail delivery failed: {}", e.kind);
                    response::INTERNAL_ERROR
                }
            };
            reply(reader.get_mut(), &res).await?;
        }
    }
}

pub(crate) async fn serve(
    listener: UnixListener,
    repo: Arc<Repository>,
    backend: Backend,
    host: String,
) -> io::Result<()> {
    let host: Rc<str> = host.into();
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::task::spawn_local(connection(
            stream,
            repo.clone(),
            backend.clone(),
            host.clone(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn spool_counts_unstuffed_bytes_and_preserves_the_next_command() {
        use std::io::{Read, Seek};
        for (max, fits) in [(6, true), (5, false)] {
            let (socket, mut client) = UnixStream::pair().unwrap();
            client.write_all(b"..abc\r\n.\r\nQUIT\r\n").await.unwrap();
            let mut reader = BufReader::new(socket);
            let result = data(&mut reader, max).await.unwrap();
            assert_eq!(result.is_some(), fits);
            if let Some(mut file) = result {
                let mut stored = Vec::new();
                file.rewind().unwrap();
                file.read_to_end(&mut stored).unwrap();
                assert_eq!(stored, b".abc\r\n");
            }
            let mut command = Vec::new();
            read_line(&mut reader, &mut command, 4097).await.unwrap();
            assert_eq!(command, b"QUIT\r\n");
        }
    }
}
