//! Google code exchange. Identity comes only from Google's authenticated userinfo response.
use crate::{
    application_error::Error,
    oauth::{unavailable, Config},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub email: String,
    #[serde(default)]
    pub verified_email: bool,
    pub name: Option<String>,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub picture: Option<String>,
    pub locale: Option<String>,
    pub timezone: Option<String>,
    pub gender: Option<String>,
    pub hd: Option<String>,
}
#[derive(Clone)]
pub struct Verified {
    pub identity: Identity,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_at: i64,
    pub scopes: Vec<String>,
}
pub async fn exchange(
    client: &reqwest::Client,
    token_url: &str,
    api: &str,
    config: &Config,
    callback: &str,
    verifier: &str,
    code: &str,
) -> Result<Verified, Error> {
    #[derive(Deserialize)]
    struct Token {
        access_token: String,
        token_type: String,
        expires_in: i64,
        refresh_token: Option<String>,
        id_token: Option<String>,
        scope: Option<String>,
    }
    let token: Token = client
        .post(token_url)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", config.client_id.as_str()),
            ("client_secret", config.secret.as_str()),
            ("code", code),
            ("redirect_uri", callback),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(|_| unavailable())?
        .error_for_status()
        .map_err(|_| unavailable())?
        .json()
        .await
        .map_err(|_| unavailable())?;
    if token.access_token.is_empty()
        || !token.token_type.eq_ignore_ascii_case("bearer")
        || token.expires_in <= 0
    {
        return Err(unavailable());
    }
    let expires_at = token
        .expires_in
        .checked_mul(1000)
        .and_then(|ttl| {
            mongodb::bson::DateTime::now()
                .timestamp_millis()
                .checked_add(ttl)
        })
        .ok_or_else(unavailable)?;
    // We do not decode/trust an unverified ID token. The authenticated userinfo
    // endpoint provides the stable ID, verified-email flag, and hosted domain.
    let identity: Identity = client
        .get(format!("{api}/userinfo"))
        .bearer_auth(&token.access_token)
        .send()
        .await
        .map_err(|_| unavailable())?
        .error_for_status()
        .map_err(|_| unavailable())?
        .json()
        .await
        .map_err(|_| unavailable())?;
    if identity.id.is_empty() || identity.email.is_empty() {
        return Err(unavailable());
    }
    // OAuth permits omission of scope when the grant exactly matches the request.
    let scopes = token
        .scope
        .as_deref()
        .unwrap_or("email profile")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    Ok(Verified {
        identity,
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        id_token: token.id_token,
        expires_at,
        scopes,
    })
}
