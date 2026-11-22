//! Resolve, validate, and pin each redirect target. Preserve the URL host for TLS.
use crate::repository::Repository;
use reqwest::{Client, Response, Url};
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
        return Err("Invalid package URL.".into());
    }
    Ok(())
}
pub async fn download(repo: &Repository, url: &str) -> Result<Response, String> {
    let mut url = Url::parse(url).map_err(|_| "Invalid package URL.")?;
    for redirects in 0..=5 {
        validate(&url)?;
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        let env = if url.scheme() == "https" {
            ["HTTPS_PROXY", "https_proxy"]
        } else {
            ["HTTP_PROXY", "http_proxy"]
        };
        let proxy = env
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()));
        if let Some(proxy) = proxy {
            // As in the legacy downloader, a configured proxy owns address policy.
            builder = builder.proxy(
                reqwest::Proxy::all(proxy).map_err(|_| "Invalid download proxy configuration.")?,
            );
        } else {
            let host = url
                .host_str()
                .ok_or("Invalid package host.")?
                .trim_start_matches('[')
                .trim_end_matches(']');
            let port = url.port_or_known_default().ok_or("Invalid package port.")?;
            let addresses = tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| "Could not resolve package host.")?;
            let blacklist = repo
                .package_ip_blacklist()
                .await
                .map_err(|_| "Could not read network policy.")?;
            let safe = addresses
                .into_iter()
                .find(|address| {
                    !SPECIAL.iter().any(|cidr| contains(cidr, address.ip()))
                        && !blacklist.lines().any(|cidr| contains(cidr, address.ip()))
                })
                .ok_or("Package host is blocked by the server's network policy.")?;
            builder = builder.resolve(host, SocketAddr::new(safe.ip(), port));
        }
        let response = builder
            .build()
            .map_err(|_| "Could not configure package download.")?
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "Package download failed.")?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            if redirects == 5 {
                return Err("Package download exceeded the redirect limit.".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
                .ok_or("Invalid package redirect.")?;
            url = url
                .join(location)
                .map_err(|_| "Invalid package redirect.")?;
        } else if response.status() == reqwest::StatusCode::OK {
            return Ok(response);
        } else {
            return Err(format!(
                "Package download returned HTTP {}.",
                response.status().as_u16()
            ));
        }
    }
    unreachable!()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_policy_matches_legacy_ranges() {
        let source = include_str!("../../../../shell/imports/constants.js");
        for cidr in SPECIAL {
            assert!(source.contains(&format!("\"{cidr}\"")));
        }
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
