//! Resolve, validate, and pin each redirect target. Preserve the URL host for TLS.
use crate::repository::Repository;
use reqwest::{Client, Url};
use std::net::{IpAddr, SocketAddr};

const SPECIAL: &[&str] = &[
    "0.0.0.0/8",
    "100.64.0.0/10",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "255.255.255.255/32",
    "::/128",
    "64:ff9b::/96",
    "::ffff:0:0/96",
    "100::/64",
    "2001::/23",
    "2001:2::/48",
    "2001:db8::/32",
    "2001:10::/28",
    "2002::/16",
    "ff00::/8",
];
fn contains(cidr: &str, address: IpAddr) -> bool {
    let (base, bits) = cidr
        .trim()
        .split_once('/')
        .map(|(ip, bits)| (ip, Some(bits)))
        .unwrap_or((cidr.trim(), None));
    let Ok(base) = base.parse::<IpAddr>() else {
        return false;
    };
    let (base, address, width) = match (base, address) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) as u128, u32::from(b) as u128, 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a), u128::from(b), 128),
        _ => return false,
    };
    let bits = match bits {
        Some(v) => match v.parse::<u32>() {
            Ok(v) if v <= width => v,
            _ => return false,
        },
        None => width,
    };
    bits == 0 || (base >> (width - bits)) == (address >> (width - bits))
}
fn validate(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return Err("Invalid HTTP URL.".into());
    }
    Ok(())
}
fn builder() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
}

async fn approved_address<'a>(
    repo: &Repository,
    url: &'a Url,
) -> Result<(&'a str, SocketAddr), String> {
    let host = url
        .host_str()
        .ok_or("Invalid HTTP host.")?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port_or_known_default().ok_or("Invalid HTTP port.")?;
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "Could not resolve HTTP host.")?;
    let blacklist = repo
        .ip_blacklist()
        .await
        .map_err(|_| "Could not read network policy.")?;
    let address = addresses
        .into_iter()
        .find(|address| {
            !SPECIAL.iter().any(|cidr| contains(cidr, address.ip()))
                && !blacklist.lines().any(|cidr| contains(cidr, address.ip()))
        })
        .ok_or("HTTP host is blocked by the server's network policy.")?;
    Ok((host, address))
}

// Server downloads and OAuth exchanges may delegate address policy to a configured proxy.
pub(crate) async fn server_client(repo: &Repository, url: &Url) -> Result<Client, String> {
    validate(url)?;
    let env = if url.scheme() == "https" {
        ["HTTPS_PROXY", "https_proxy"]
    } else {
        ["HTTP_PROXY", "http_proxy"]
    };
    let builder = if let Some(proxy) = env
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()))
    {
        builder()
            .proxy(reqwest::Proxy::all(proxy).map_err(|_| "Invalid download proxy configuration.")?)
    } else {
        let (host, address) = approved_address(repo, url).await?;
        builder().resolve(host, address)
    };
    builder
        .build()
        .map_err(|_| "Could not configure outbound HTTP.".into())
}

#[derive(Default)]
pub(crate) struct SessionTransport {
    pinned: std::cell::RefCell<Option<PinnedClient>>,
}
struct PinnedClient {
    origin: String,
    address: SocketAddr,
    client: Client,
}
impl SessionTransport {
    pub(crate) async fn client(&self, repo: &Repository, url: &Url) -> Result<Client, String> {
        validate(url)?;
        let (host, address) = approved_address(repo, url).await?;
        let origin = url.origin().ascii_serialization();
        let mut pinned = self.pinned.borrow_mut();
        if let Some(previous) = pinned.as_ref() {
            if previous.origin == origin && previous.address == address {
                return Ok(previous.client.clone());
            }
        }
        let client = builder()
            .resolve(host, address)
            .retry(reqwest::retry::never())
            .read_timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|_| "Could not configure outbound HTTP.")?;
        *pinned = Some(PinnedClient {
            origin,
            address,
            client: client.clone(),
        });
        Ok(client)
    }
}
pub(crate) async fn bounded_body(
    mut response: reqwest::Response,
    limit: usize,
    too_large: &'static str,
) -> Result<Vec<u8>, &'static str> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Incomplete HTTP response")?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn push_client(repo: &Repository, url: &Url) -> Result<Client, String> {
    validate(url)?;
    let (host, address) = approved_address(repo, url).await?;
    builder()
        .resolve(host, address)
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| "Could not configure push transport.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_policy_blocks_special_ranges() {
        for ip in [
            "0.1.2.3",
            "100.64.1.2",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "ff02::1",
        ] {
            assert!(SPECIAL
                .iter()
                .any(|cidr| contains(cidr, ip.parse().unwrap())));
        }
        assert!(contains("127.0.0.0/8", "127.1.2.3".parse().unwrap()));
        assert!(contains("::1", "::1".parse().unwrap()));
        assert!(!contains("::/0", "127.0.0.1".parse().unwrap()));
        assert!(!contains("invalid", "127.0.0.1".parse().unwrap()));
        for url in [
            "file:///tmp/app.spk",
            "https://user:secret@example.test/app.spk",
        ] {
            assert!(validate(&Url::parse(url).unwrap()).is_err());
        }
    }
}
