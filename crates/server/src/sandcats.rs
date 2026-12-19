//! Maintain managed DNS when Rust is the primary shell. Never log provider bodies or credentials.
mod sandhost;
use reqwest::{Client, ClientBuilder, Url};
use std::{io::Read, net::Ipv4Addr, os::unix::fs::OpenOptionsExt, path::Path, time::Duration};

#[derive(Debug)]
pub(crate) enum Error {
    Config,
    Provider,
}

fn read_private(dir: &Path, name: &str, max: u64) -> Result<Vec<u8>, Error> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name))
        .map_err(|_| Error::Config)?;
    if !file.metadata().map_err(|_| Error::Config)?.is_file() {
        return Err(Error::Config);
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Config)?;
    if bytes.len() as u64 > max {
        return Err(Error::Config);
    }
    Ok(bytes)
}

fn client(bind: Ipv4Addr) -> Result<ClientBuilder, Error> {
    Ok(crate::tls::certificate_client()
        .map_err(|_| Error::Config)?
        .local_address(std::net::IpAddr::V4(bind))
        .timeout(Duration::from_secs(20)))
}

struct Legacy {
    client: Client,
    label: String,
    domain: String,
    bind: Ipv4Addr,
}
impl Legacy {
    fn load(dir: &Path, label: &str, domain: &str, bind: Ipv4Addr) -> Result<Self, Error> {
        let mut cert = read_private(dir, "id_rsa.pub", 65536)?;
        cert.push(b'\n');
        cert.extend(read_private(dir, "id_rsa", 65536)?);
        let identity = reqwest::Identity::from_pem(&cert).map_err(|_| Error::Config)?;
        Ok(Self {
            client: client(bind)?
                .identity(identity)
                .build()
                .map_err(|_| Error::Config)?,
            label: label.to_owned(),
            domain: domain.to_owned(),
            bind,
        })
    }
    async fn update(&self) -> Result<(), Error> {
        let socket = tokio::net::UdpSocket::bind((self.bind, 0))
            .await
            .map_err(|_| Error::Provider)?;
        socket
            .connect((self.domain.as_str(), 8080))
            .await
            .map_err(|_| Error::Provider)?;
        let mut random = [0; 12];
        getrandom::fill(&mut random).map_err(|_| Error::Config)?;
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let nonce = URL_SAFE_NO_PAD.encode(random);
        socket
            .send(format!("{} {nonce}", self.label).as_bytes())
            .await
            .map_err(|_| Error::Provider)?;
        let mut reply = [0; 128];
        if let Ok(result) =
            tokio::time::timeout(Duration::from_secs(10), socket.recv(&mut reply)).await
        {
            let n = result.map_err(|_| Error::Provider)?;
            if reply[..n] == *nonce.as_bytes() {
                self.client
                    .post(format!("https://{}/update", self.domain))
                    .header("X-Sand", "cats")
                    .form(&[("rawHostname", &self.label)])
                    .send()
                    .await
                    .map_err(|_| Error::Provider)?
                    .error_for_status()
                    .map_err(|_| Error::Provider)?;
            }
        }
        Ok(())
    }
}

pub(crate) struct ManagedDns(Provider);

enum Provider {
    Sandhost(Box<sandhost::Sandhost>),
    Legacy(Legacy),
}
impl Provider {
    fn load(url: &str, domain: &str, backend: &str) -> Result<Self, Error> {
        let var = |key| std::env::var(key).unwrap_or_default();
        let url = Url::parse(url).map_err(|_| Error::Config)?;
        let hostname = url.host_str().ok_or(Error::Config)?;
        let label = hostname
            .strip_suffix(&format!(".{domain}"))
            .ok_or(Error::Config)?;
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(Error::Config);
        }
        let dir = Path::new("/var/sandcats");
        let bind = match var("BIND_IP").parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(ip)) if !ip.is_loopback() => ip,
            Ok(ip) if ip.is_loopback() || ip.is_unspecified() => Ipv4Addr::UNSPECIFIED,
            _ => return Err(Error::Config),
        };
        match backend {
            "sandhost" if label.len() <= 20 => {
                Ok(Self::Sandhost(Box::new(sandhost::Sandhost::load(
                    dir,
                    label,
                    hostname,
                    bind,
                    &var("SANDCATS_ADDRESS_MODE"),
                    &var("SANDCATS_IP_ADDRESS"),
                )?)))
            }
            "legacy" => Ok(Self::Legacy(Legacy::load(dir, label, domain, bind)?)),
            _ => Err(Error::Config),
        }
    }
    async fn update(&mut self) -> Result<(), Error> {
        match self {
            Self::Legacy(l) => l.update().await,
            Self::Sandhost(s) => s.update().await,
        }
    }
}
impl ManagedDns {
    pub(crate) fn is_legacy(&self) -> bool {
        matches!(self.0, Provider::Legacy(_))
    }

    pub(crate) fn load(url: &str, domain: &str, backend: &str) -> Result<Self, Error> {
        Ok(Self(Provider::load(url, domain, backend)?))
    }

    /// Only operate on the TXT record belonging to this installation.
    pub(crate) async fn challenge(
        &self,
        host: &str,
        value: &str,
        remove: bool,
    ) -> Result<(), Error> {
        match &self.0 {
            Provider::Sandhost(s) => s.challenge(host, value, remove).await,
            Provider::Legacy(l) => {
                if host != format!("{}.{}", l.label, l.domain) {
                    return Err(Error::Config);
                }
                let mut fields = vec![("rawHostname", l.label.as_str())];
                if !remove {
                    fields.push(("value", value));
                }
                let response = l
                    .client
                    .post(format!("https://{}/acme-challenge", l.domain))
                    .header("X-Sand", "cats")
                    .form(&fields)
                    .send()
                    .await
                    .map_err(|_| Error::Provider)?;
                if response.status() == reqwest::StatusCode::OK {
                    Ok(())
                } else {
                    Err(Error::Provider)
                }
            }
        }
    }
}

pub(crate) async fn run(url: String, domain: String) {
    let mut provider = None;
    let mut delay = 60u64;
    loop {
        let cycle = async {
            if provider.is_none() {
                provider = Some(Provider::load(
                    &url,
                    &domain,
                    &std::env::var("SANDCATS_BACKEND").unwrap_or_default(),
                )?);
            }
            provider.as_mut().unwrap().update().await
        }
        .await;
        if let Err(e) = cycle {
            eprintln!("Rust shell managed DNS update failed ({e:?}); retrying");
            provider = None;
            delay = (delay * 2).min(900);
        } else {
            delay = 60;
        }
        let jitter = u64::from(getrandom::u32().unwrap_or(50) % 21);
        tokio::time::sleep(Duration::from_millis(delay * (900 + jitter * 10))).await;
    }
}
