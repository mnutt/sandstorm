//! OIDC verification uses the provider's configured metadata and current signing keys.
use crate::{
    application_error::Error,
    oauth::{unavailable, Config},
};
use openidconnect::{
    core::{CoreClient, CoreGenderClaim, CoreJsonWebKeySet, CoreProviderMetadata},
    url::Host,
    AccessTokenHash, AuthType, AuthorizationCode, ClientId, ClientSecret, Nonce,
    OAuth2TokenResponse, PkceCodeVerifier, RedirectUrl, TokenResponse, UserInfoClaims,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize)]
pub struct Configuration {
    pub metadata: CoreProviderMetadata,
    pub authentication: ClientAuthentication,
    pub scopes: Vec<String>,
}
#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
pub enum ClientAuthentication {
    Basic,
    Post,
    None,
}
impl Configuration {
    pub fn validate(&self) -> Result<(), Error> {
        let issuer = self.metadata.issuer().url();
        let allow_http = issuer.scheme() == "http";
        let valid = |url: &reqwest::Url| {
            url.scheme() == "https"
                || (allow_http
                    && url.scheme() == "http"
                    && match url.host() {
                        Some(Host::Domain("localhost")) => true,
                        Some(Host::Ipv4(ip)) => ip.is_loopback(),
                        Some(Host::Ipv6(ip)) => ip.is_loopback(),
                        _ => false,
                    })
        };
        let safe = |url: &reqwest::Url| {
            valid(url)
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        };
        if !safe(issuer)
            || issuer.query().is_some()
            || !safe(self.metadata.authorization_endpoint().url())
            || !safe(self.metadata.jwks_uri().url())
            || !self
                .metadata
                .token_endpoint()
                .is_some_and(|url| safe(url.url()))
            || !self
                .metadata
                .userinfo_endpoint()
                .is_some_and(|url| safe(url.url()))
            || self.scopes.iter().any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
            })
        {
            return Err(unavailable());
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct AdditionalClaims {
    username: Option<String>,
}
impl openidconnect::AdditionalClaims for AdditionalClaims {}
#[derive(Clone)]
pub struct Verified {
    pub(crate) config: [u8; 32],
    pub issuer: String,
    pub subject: String,
    pub username: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
}
pub async fn exchange(
    http: &reqwest::Client,
    config: &Config,
    callback: &str,
    verifier: &str,
    nonce: &str,
    code: &str,
) -> Result<Verified, Error> {
    let oidc = config.oidc.as_ref().ok_or_else(unavailable)?;
    oidc.validate()?;
    let keys = CoreJsonWebKeySet::fetch_async(oidc.metadata.jwks_uri(), http)
        .await
        .map_err(|_| unavailable())?;
    let secret = if oidc.authentication == ClientAuthentication::None {
        None
    } else {
        Some(ClientSecret::new(config.secret.clone()))
    };
    let client = CoreClient::from_provider_metadata(
        oidc.metadata.clone().set_jwks(keys),
        ClientId::new(config.client_id.clone()),
        secret,
    )
    .set_auth_type(if oidc.authentication == ClientAuthentication::Basic {
        AuthType::BasicAuth
    } else {
        AuthType::RequestBody
    })
    .set_redirect_uri(RedirectUrl::new(callback.into()).map_err(|_| unavailable())?);
    let tokens = client
        .exchange_code(AuthorizationCode::new(code.into()))
        .map_err(|_| unavailable())?
        .set_pkce_verifier(PkceCodeVerifier::new(verifier.into()))
        .request_async(http)
        .await
        .map_err(|_| unavailable())?;
    if tokens.access_token().secret().is_empty() {
        return Err(unavailable());
    }
    let token = tokens.id_token().ok_or_else(unavailable)?;
    // Additional audiences are valid only with this client's authorized-party
    // claim; enforce that below rather than rejecting all multi-audience tokens.
    let verifier = client
        .id_token_verifier()
        .set_other_audience_verifier_fn(|_| true);
    let claims = token
        .claims(&verifier, &Nonce::new(nonce.into()))
        .map_err(|_| unavailable())?;
    // The library validates audiences, but leaves authorized-party policy to callers.
    if claims
        .authorized_party()
        .is_some_and(|party| party.as_str() != config.client_id)
        || (claims.audiences().len() > 1 && claims.authorized_party().is_none())
        || claims.subject().as_str().is_empty()
    {
        return Err(unavailable());
    }
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            tokens.access_token(),
            token.signing_alg().map_err(|_| unavailable())?,
            token.signing_key(&verifier).map_err(|_| unavailable())?,
        )
        .map_err(|_| unavailable())?;
        if actual != *expected {
            return Err(unavailable());
        }
    }
    let identity: UserInfoClaims<AdditionalClaims, CoreGenderClaim> = client
        .user_info(
            tokens.access_token().clone(),
            Some(claims.subject().clone()),
        )
        .map_err(|_| unavailable())?
        .request_async(http)
        .await
        .map_err(|_| unavailable())?;
    let expires_at = tokens
        .expires_in()
        .map(|ttl| {
            i64::try_from(ttl.as_secs())
                .ok()
                .and_then(|ttl| {
                    (mongodb::bson::DateTime::now().timestamp_millis() / 1000).checked_add(ttl)
                })
                .ok_or_else(unavailable)
        })
        .transpose()?;
    Ok(Verified {
        config: config.fingerprint(),
        issuer: oidc.metadata.issuer().to_string(),
        subject: claims.subject().to_string(),
        username: identity.additional_claims().username.clone().or_else(|| {
            identity
                .preferred_username()
                .map(|value| value.as_str().to_owned())
        }),
        name: identity
            .name()
            .and_then(|name| name.get(None))
            .map(|value| value.as_str().to_owned()),
        email_verified: identity.email_verified() == Some(true),
        email: identity.email().map(|value| value.as_str().to_owned()),
        access_token: tokens.access_token().secret().clone(),
        refresh_token: tokens.refresh_token().map(|token| token.secret().clone()),
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(issuer: &str, endpoint: &str) -> Result<(), Error> {
        Configuration {
            metadata: serde_json::from_value(serde_json::json!({
                "issuer": issuer,
                "authorization_endpoint": endpoint,
                "token_endpoint": endpoint,
                "userinfo_endpoint": endpoint,
                "jwks_uri": endpoint,
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"]
            }))
            .unwrap(),
            authentication: ClientAuthentication::Basic,
            scopes: vec![],
        }
        .validate()
    }

    #[test]
    fn plaintext_requires_a_loopback_issuer_and_loopback_http_endpoints() {
        let secure = "https://identity.example";
        assert!(validate(secure, secure).is_ok());
        for local in ["http://localhost:8000", "http://127.1.2.3", "http://[::1]"] {
            assert!(validate(local, local).is_ok());
            assert!(validate(local, secure).is_ok());
            assert!(validate(secure, local).is_err());
        }
        for remote in [
            "http://identity.example",
            "http://localhost.example",
            "http://10.0.0.1",
            "http://[::2]",
        ] {
            assert!(validate(remote, secure).is_err());
            assert!(validate("http://localhost", remote).is_err());
        }
    }
}
