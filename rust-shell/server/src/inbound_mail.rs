//! The gateway terminates STARTTLS. This private socket receives plaintext SMTP.
mod delivery;
mod message;
mod queue;

use crate::{backend::Backend, repository::Repository};
use mailin::{response, Action, Handler, Response, SessionBuilder};
use std::{
    cell::RefCell, collections::BTreeMap, io, net::Ipv4Addr, rc::Rc, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Semaphore,
};

type Destinations = BTreeMap<String, (String, String)>;

// Limit active connections separately from transactions using a spool and MIME workspace.
const CONNECTIONS: usize = 32;
const RECEIVERS: usize = 2;

#[derive(Default)]
struct Envelope {
    sender: String,
    destinations: Destinations,
    lookup: Option<String>,
}

struct Receiver(Rc<RefCell<Envelope>>);

impl Handler for Receiver {
    fn mail(&mut self, _: std::net::IpAddr, _: &str, _: &str) -> Response {
        *self.0.borrow_mut() = Envelope::default();
        response::OK
    }

    fn rcpt(&mut self, to: &str) -> Response {
        let Some((local, domain)) = to.split_once('@') else {
            return response::BAD_MAILBOX;
        };
        if local.is_empty() || domain.is_empty() {
            return response::BAD_MAILBOX;
        }
        let mut envelope = self.0.borrow_mut();
        // mailin retains the MAIL/RCPT state on an error. First ask the async
        // caller to resolve the parsed mailbox, then admit a new recipient on replay.
        if envelope.lookup.take().is_some() {
            return response::OK;
        }
        envelope.lookup = Some(local.to_owned());
        response::INTERNAL_ERROR
    }

    fn data_start(&mut self, _: &str, from: &str, _: bool, _: &[String]) -> Response {
        self.0.borrow_mut().sender = from.to_owned();
        response::OK
    }
}

async fn command(
    smtp: &mut mailin::Session<Receiver>,
    envelope: &RefCell<Envelope>,
    line: &[u8],
    resolve: impl AsyncFnOnce(&str) -> Result<(String, String), crate::repository::Error>,
) -> Response {
    let response = smtp.process(line);
    let Some(public_id) = envelope.borrow().lookup.clone() else {
        return response;
    };
    // mailin retains every accepted RCPT until DATA. A duplicate mailbox is
    // already in its transaction, including aliases differing only by domain.
    let result = if envelope.borrow().destinations.contains_key(&public_id) {
        response::OK
    } else {
        match resolve(&public_id).await {
            Ok(identity) => {
                envelope
                    .borrow_mut()
                    .destinations
                    .insert(public_id, identity);
                smtp.process(line)
            }
            Err(crate::repository::Error::GrainUnavailable) => response::NO_MAILBOX,
            Err(_) => response::INTERNAL_ERROR,
        }
    };
    envelope.borrow_mut().lookup = None;
    result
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
    host: String,
    envelope: Envelope,
    mut file: std::fs::File,
) -> capnp::Result<Response> {
    let encoded = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek};
        let mut raw = Vec::new();
        file.rewind()?;
        file.read_to_end(&mut raw)?;
        Ok::<_, io::Error>(message::encode(&raw, &envelope.sender, &host))
    })
    .await
    .map_err(|e| capnp::Error::failed(e.to_string()))??;
    let encoded = match encoded {
        Ok(bytes) => bytes,
        Err(rejection) => return Ok(rejection),
    };
    queue::enqueue(&repo, &envelope.destinations, &encoded).await?;
    Ok(response::OK)
}

async fn connection(
    socket: UnixStream,
    repo: Arc<Repository>,
    capacity: Arc<Semaphore>,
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
        let res = command(&mut smtp, &envelope, &line, async |public_id| {
            repo.mailbox_grain(public_id).await
        })
        .await;
        if res.code == 250
            && line
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"MAIL "))
        {
            bounce = null_sender;
        }
        reply(reader.get_mut(), &res).await?;
        if res.action == Action::Close {
            return Ok(());
        }
        if res.code == 354 {
            let mut transaction = std::mem::take(&mut *envelope.borrow_mut());
            let file = data(&mut reader, RPC_WORDS * 8).await?;
            smtp.process(b".\r\n");
            let Some(file) = file else {
                reply(reader.get_mut(), &response::NO_STORAGE).await?;
                continue;
            };
            if bounce {
                transaction.sender.clear();
            }
            // Completed DATA remains on disk while earlier messages are being
            // decoded and persisted. Receiving clients can continue to spool.
            let permit = capacity.acquire().await.expect("listener owns semaphore");
            let result = received(repo.clone(), host.to_string(), transaction, file).await;
            drop(permit);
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
    let connections = Arc::new(Semaphore::new(CONNECTIONS));
    let capacity = Arc::new(Semaphore::new(RECEIVERS));
    tokio::task::spawn_local(queue::run(repo.clone(), backend));
    loop {
        let slot = connections
            .clone()
            .acquire_owned()
            .await
            .expect("listener owns semaphore");
        let (stream, _) = accept_with_retry(|| listener.accept()).await?;
        let client = connection(stream, repo.clone(), capacity.clone(), host.clone());
        tokio::task::spawn_local(async move {
            let _slot = slot;
            let _ = client.await;
        });
    }
}

async fn accept_with_retry<T, F: std::future::Future<Output = io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> io::Result<T> {
    let mut backoff = Duration::from_millis(10);
    loop {
        match accept().await {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK)
                ) =>
            {
                return Err(err)
            }
            Err(err) => {
                eprintln!("Inbound SMTP accept failed: {err}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rcpt_preserves_accepted_mailboxes_and_reports_each_lookup_result() {
        let envelope = Rc::new(RefCell::new(Envelope::default()));
        let mut smtp = SessionBuilder::new("localhost")
            .build(Ipv4Addr::LOCALHOST.into(), Receiver(envelope.clone()));
        let calls = std::cell::Cell::new(0);
        let lookup = async |id: &str| {
            calls.set(calls.get() + 1);
            match id {
                "temp" => Err(crate::repository::Error::Unavailable),
                "absent" => Err(crate::repository::Error::GrainUnavailable),
                _ => Ok(("grain".into(), "owner".into())),
            }
        };
        for (line, code) in [
            ("EHLO test", 250),
            ("MAIL FROM:<user@test>", 250),
            ("RCPT TO:<absent@test>", 550),
            ("RCPT TO:<real@test>", 250),
            ("RCPT TO:<temp@test>", 451),
            ("RCPT TO:<real@alias>", 250),
            ("DATA", 354),
        ] {
            assert_eq!(
                command(
                    &mut smtp,
                    &envelope,
                    format!("{line}\r\n").as_bytes(),
                    &lookup
                )
                .await
                .code,
                code
            );
        }
        assert_eq!(calls.get(), 3);
        assert_eq!(
            envelope.borrow().destinations,
            Destinations::from([("real".into(), ("grain".into(), "owner".into()))])
        );
        smtp.process(b".\r\n");
        assert_eq!(smtp.process(b"MAIL FROM:<second@test>\r\n").code, 250);
        assert!(envelope.borrow().destinations.is_empty());
    }

    #[tokio::test]
    async fn accept_recovers_from_temporary_errors_and_reports_invalid_listener() {
        let mut results = [Err(io::Error::from_raw_os_error(libc::EMFILE)), Ok(7)].into_iter();
        assert_eq!(
            accept_with_retry(|| std::future::ready(results.next().unwrap()))
                .await
                .unwrap(),
            7
        );
        let result = accept_with_retry(|| {
            std::future::ready(Err::<(), _>(io::Error::from_raw_os_error(libc::EBADF)))
        })
        .await;
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EBADF));
    }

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
