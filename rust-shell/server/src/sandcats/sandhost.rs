//! Sandhost v1 signs the origin, path and exact URL-encoded body of every mutation.
use super::{client, read_private, Error};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{Client, Url};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use rustls::pki_types::{pem::PemObject, PrivateKeyDer};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{net::Ipv4Addr, path::Path, time::Duration};

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Publication {
    Pending,
    Synced,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum AddressMode {
    Observed,
    Explicit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    hostname: String,
    publication: Publication,
    address_mode: AddressMode,
    ip_address: Option<Ipv4Addr>,
}

pub(super) struct Sandhost {
    client: Client,
    origin: String,
    token: String,
    key: RsaKeyPair,
    label: String,
    hostname: String,
    explicit: Option<Ipv4Addr>,
    cached: Option<(std::time::Instant, State)>,
}

fn webkey(raw: &[u8]) -> Result<(String, String), Error> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::Config)?.trim();
    let url = Url::parse(text).map_err(|_| Error::Config)?;
    let token = url.fragment().ok_or(Error::Config)?;
    if url.scheme() != "https"
        || url.path() != "/"
        || url.query().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Config);
    }
    Ok((url.origin().ascii_serialization(), token.to_owned()))
}

impl Sandhost {
    pub(super) fn load(
        dir: &Path,
        label: &str,
        hostname: &str,
        bind: Ipv4Addr,
        mode: &str,
        address: &str,
    ) -> Result<Self, Error> {
        let explicit = match mode {
            "explicit" => {
                let ip: Ipv4Addr = address.parse().map_err(|_| Error::Config)?;
                if ip.octets()[0] != 100 || !(64..128).contains(&ip.octets()[1]) {
                    return Err(Error::Config);
                }
                Some(ip)
            }
            "observed" if address.is_empty() => None,
            _ => return Err(Error::Config),
        };
        let (origin, token) = webkey(&read_private(dir, "api-webkey", 8192)?)?;
        let pem = read_private(dir, "id_rsa", 65536)?;
        let key = match PrivateKeyDer::from_pem_slice(&pem).map_err(|_| Error::Config)? {
            PrivateKeyDer::Pkcs1(key) => RsaKeyPair::from_der(key.secret_pkcs1_der()),
            PrivateKeyDer::Pkcs8(key) => RsaKeyPair::from_pkcs8(key.secret_pkcs8_der()),
            _ => return Err(Error::Config),
        }
        .map_err(|_| Error::Config)?;
        Ok(Self {
            client: client(bind)?.build().map_err(|_| Error::Config)?,
            origin,
            token,
            key,
            label: label.to_owned(),
            hostname: hostname.to_owned(),
            explicit,
            cached: None,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.origin))
            .bearer_auth(&self.token)
            .header("X-Sandstorm-Passthrough", "address")
    }
    async fn signed(&self, path: &str, fields: &[(&str, &str)]) -> Result<State, Error> {
        let mut fields = fields.to_vec();
        fields.push(("rawHostname", &self.label));
        let body = serde_urlencoded::to_string(&fields).map_err(|_| Error::Config)?;
        let time = mongodb::bson::DateTime::now().timestamp_millis();
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|_| Error::Config)?;
        let nonce = URL_SAFE_NO_PAD.encode(nonce);
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()));
        let text = format!(
            "sandhost-v1\n{}\nPOST\n{path}\n{time}\n{nonce}\n{hash}",
            self.origin
        );
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                text.as_bytes(),
                &mut signature,
            )
            .map_err(|_| Error::Config)?;
        let result = self
            .request(reqwest::Method::POST, path)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("X-Sandstorm-App-Sandhost", "cats")
            .header("X-Sandstorm-App-Sandhost-Timestamp", time)
            .header("X-Sandstorm-App-Sandhost-Nonce", nonce)
            .header(
                "X-Sandstorm-App-Sandhost-Signature",
                URL_SAFE_NO_PAD.encode(signature),
            )
            .body(body);
        let state: State = json(result).await?;
        if state.hostname != self.hostname {
            return Err(Error::Provider);
        }
        Ok(state)
    }

    pub(super) async fn challenge(
        &self,
        host: &str,
        value: &str,
        remove: bool,
    ) -> Result<(), Error> {
        if host != self.hostname {
            return Err(Error::Config);
        }
        let mut fields = vec![("value", value)];
        if remove {
            fields.push(("action", "remove"));
        }
        tokio::time::timeout(Duration::from_secs(120), async {
            let mut state = self.signed("/acme-challenge", &fields).await?;
            while state.publication == Publication::Pending {
                tokio::time::sleep(Duration::from_secs(2)).await;
                state = self.signed("/status", &[]).await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::Provider)?
    }

    pub(super) async fn update(&mut self) -> Result<(), Error> {
        let (at, state) = match self.cached.take() {
            Some((at, state))
                if at.elapsed() < Duration::from_secs(300)
                    && state.publication != Publication::Pending =>
            {
                (at, state)
            }
            _ => (
                std::time::Instant::now(),
                self.signed("/status", &[]).await?,
            ),
        };
        if state.publication == Publication::Pending {
            return Ok(());
        }
        let state = match self.explicit {
            Some(ip) if state.address_mode != AddressMode::Explicit => {
                self.signed(
                    "/set-address-mode",
                    &[("addressMode", "explicit"), ("ipAddress", &ip.to_string())],
                )
                .await?
            }
            Some(ip) if state.ip_address != Some(ip) => {
                self.signed("/update-address", &[("ipAddress", &ip.to_string())])
                    .await?
            }
            Some(_) => state,
            None if state.address_mode != AddressMode::Observed => {
                self.signed("/set-address-mode", &[("addressMode", "observed")])
                    .await?
            }
            None => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Observed {
                    ip_address: Ipv4Addr,
                }
                let observed: Observed = json(
                    self.request(reqwest::Method::GET, "/check-ip")
                        .header("Cache-Control", "no-cache"),
                )
                .await?;
                let ip = observed.ip_address;
                let [a, b, _, _] = ip.octets();
                if ip.is_loopback()
                    || ip.is_private()
                    || ip.is_link_local()
                    || ip.is_documentation()
                    || a == 0
                    || a >= 224
                    || a == 100 && (64..128).contains(&b)
                    || a == 198 && matches!(b, 18 | 19)
                {
                    return Err(Error::Provider);
                }
                if state.ip_address != Some(ip) {
                    self.signed("/update", &[]).await?
                } else {
                    state
                }
            }
        };
        self.cached = Some((at, state));
        Ok(())
    }
}

async fn json<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T, Error> {
    let mut response = req
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| Error::Provider)?
        .error_for_status()
        .map_err(|_| Error::Provider)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Provider)? {
        if bytes.len() + chunk.len() > 65536 {
            return Err(Error::Provider);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_credentials_require_a_host_only_https_webkey() {
        assert_eq!(
            webkey(b"https://EXAMPLE.test/#demo\n").unwrap(),
            ("https://example.test".into(), "demo".into())
        );
        for bad in [
            "http://example.test/#demo",
            "https://user@example.test/#demo",
            "https://example.test/path#demo",
            "https://example.test/?q=x#demo",
            "https://example.test/",
        ] {
            assert!(webkey(bad.as_bytes()).is_err());
        }
    }
}
