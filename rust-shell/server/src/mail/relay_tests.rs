//! Exercise the SMTP client against a local relay with an ephemeral private CA.
use super::{configuration, transport, MailSettings};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

fn relay_identity(name: &str) -> (TlsAcceptor, String) {
    let mut root = CertificateParams::new(Vec::new()).unwrap();
    root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root_key = KeyPair::generate().unwrap();
    let ca = root.self_signed(&root_key).unwrap().pem();
    let issuer = Issuer::new(root, root_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![name.to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    (TlsAcceptor::from(Arc::new(server)), ca)
}

async fn expect_command(stream: &mut (impl AsyncRead + Unpin), verb: &str) -> io::Result<()> {
    let mut command = String::new();
    BufReader::new(stream).read_line(&mut command).await?;
    assert_eq!(command.split_ascii_whitespace().next(), Some(verb));
    Ok(())
}

async fn hello(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<()> {
    stream.write_all(b"220 fixture relay\r\n").await?;
    expect_command(stream, "EHLO").await
}

#[tokio::test]
async fn private_relay_verifies_the_name_and_chain_in_both_tls_modes() {
    for (scheme, name, trust_ca, should_connect) in [
        ("smtps", "127.0.0.1", true, true),
        ("smtp", "127.0.0.1", true, true),
        ("smtps", "other.example", true, false),
        ("smtps", "127.0.0.1", false, false),
    ] {
        let (acceptor, ca) = relay_identity(name);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut config = configuration(
            Default::default(),
            Some(&format!("{scheme}://127.0.0.1:{port}")),
        )
        .unwrap();
        if trust_ca {
            config.ca_pem = ca.clone();
        }
        let transport = transport(&config, false).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await?;
            if scheme == "smtp" {
                hello(&mut socket).await?;
                socket
                    .write_all(b"250-localhost\r\n250 STARTTLS\r\n")
                    .await?;
                expect_command(&mut socket, "STARTTLS").await?;
                socket.write_all(b"220 Proceed\r\n").await?;
            }
            let mut tls = acceptor.accept(socket).await?;
            if scheme == "smtps" {
                hello(&mut tls).await?;
            } else {
                expect_command(&mut tls, "EHLO").await?;
            }
            tls.write_all(b"250 localhost\r\n").await?;
            expect_command(&mut tls, "NOOP").await?;
            tls.write_all(b"250 ok\r\n").await
        };
        let (sent, served) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(transport.test_connection(), server)
        })
        .await
        .unwrap();
        assert_eq!(
            sent.unwrap_or(false),
            should_connect,
            "{scheme} {name} trust_ca={trust_ca}"
        );
        assert_eq!(served.is_ok(), should_connect);
    }
}

#[tokio::test]
async fn plaintext_relay_is_only_usable_anonymously_without_extra_trust() {
    let (_, ca) = relay_identity("127.0.0.1");
    for (auth, custom_ca) in [(false, false), (true, false), (false, true)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = MailSettings {
            hostname: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            username: if auth {
                "example".into()
            } else {
                String::new()
            },
            password: if auth {
                "fixture".into()
            } else {
                String::new()
            },
            ca_pem: if custom_ca { ca.clone() } else { String::new() },
            ..Default::default()
        };
        let client = transport(&config, false).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            hello(&mut socket).await.unwrap();
            socket
                .write_all(b"250-localhost\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(&mut socket)
                .read_line(&mut line)
                .await
                .unwrap();
            match line.split_whitespace().next() {
                Some("NOOP") => {
                    assert!(!auth && !custom_ca);
                    socket.write_all(b"250 ok\r\n").await.unwrap();
                }
                Some("QUIT") => {
                    socket.write_all(b"221 goodbye\r\n").await.unwrap();
                }
                Some("STARTTLS") => {
                    socket.write_all(b"502 Unsupported\r\n").await.unwrap();
                }
                None => (),
                _ => panic!("Unexpected SMTP command to plaintext fixture"),
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(client.test_connection(), server)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_or(false), !auth && !custom_ca);
    }
}
