//! GitHub token exchange and identity projection.
use crate::{
    application_error::Error,
    oauth::{unavailable, Config},
};
use serde::{Deserialize, Serialize};
#[derive(Clone, Serialize, Deserialize)]
pub struct Email {
    pub email: String,
    pub verified: bool,
    pub primary: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: i64,
    pub login: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    pub company: Option<String>,
    pub blog: Option<String>,
    pub location: Option<String>,
    pub bio: Option<String>,
}
// Constructed only after the provider's token and identity endpoints succeed.
#[derive(Clone)]
pub struct Verified {
    pub identity: Identity,
    pub emails: Vec<Email>,
    pub access_token: String,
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
    }
    let token: Token = client
        .post(token_url)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", config.client_id.as_str()),
            ("client_secret", config.secret.as_str()),
            ("code", code),
            ("redirect_uri", callback),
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
    if !token.token_type.eq_ignore_ascii_case("bearer") || token.access_token.is_empty() {
        return Err(unavailable());
    }
    let identity: Identity = client
        .get(format!("{}/user", api))
        .bearer_auth(&token.access_token)
        .send()
        .await
        .map_err(|_| unavailable())?
        .error_for_status()
        .map_err(|_| unavailable())?
        .json()
        .await
        .map_err(|_| unavailable())?;
    if identity.id <= 0 || identity.login.is_empty() {
        return Err(unavailable());
    }
    // Email discovery is advisory, as in the existing GitHub provider. Never
    // infer verification from the public /user email field.
    let emails = async {
        client
            .get(format!("{}/user/emails", api))
            .bearer_auth(&token.access_token)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Vec<Email>>()
            .await
            .ok()
    }
    .await
    .unwrap_or_default();
    Ok(Verified {
        identity,
        emails,
        access_token: token.access_token,
    })
}
