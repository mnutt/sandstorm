//! GitHub OAuth transport and short-lived browser-bound attempts. No token exchange replay.
use crate::{application_error::Error, repository::Repository};
use axum::http::StatusCode;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const STATE_PREFIX: &str = "rust_github_";
const LIFETIME: Duration = Duration::from_secs(300);
#[derive(Clone)]
pub struct Config {
    pub client_id: String,
    pub secret: String,
}
impl Config {
    fn fingerprint(&self) -> Vec<u8> {
        Sha256::digest(format!("{}\0{}", self.client_id, self.secret)).to_vec()
    }
}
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
enum Progress {
    Pending,
    Exchanging,
    Ready(Box<Verified>),
    Failed,
}
struct Attempt {
    binding: String,
    expires: Instant,
    verifier: String,
    callback: String,
    config: Vec<u8>,
    progress: Progress,
}
#[derive(Clone)]
pub struct Github {
    attempts: Arc<Mutex<HashMap<String, Attempt>>>,
    client: reqwest::Client,
    authorize: String,
    token: String,
    api: String,
    callback: String,
}
pub enum Completion {
    Pending,
    Verified(Box<Verified>),
}
fn invalid() -> Error {
    (
        StatusCode::FORBIDDEN,
        "GitHub authorization expired or does not belong to this session. Start again.".into(),
    )
}
fn unavailable() -> Error {
    (
        StatusCode::FAILED_DEPENDENCY,
        "GitHub authorization could not be completed. Start again.".into(),
    )
}
fn random() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
impl Github {
    pub fn new(main_url: &str) -> Self {
        Self {
            attempts: Default::default(),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .user_agent("Sandstorm Rust shell")
                .build()
                .expect("GitHub HTTP client"),
            authorize: "https://github.com/login/oauth/authorize".into(),
            token: "https://github.com/login/oauth/access_token".into(),
            api: "https://api.github.com".into(),
            callback: format!("{}/_oauth/github", main_url.trim_end_matches('/')),
        }
    }
    #[cfg(test)]
    pub fn test_provider(base: &str) -> Self {
        let mut service = Self::new("https://main.test");
        service.authorize = format!("{base}/authorize");
        service.token = format!("{base}/token");
        service.api = base.into();
        service
    }
    #[cfg(test)]
    pub fn expire_for_test(&self, request: &str) {
        self.attempts
            .lock()
            .unwrap()
            .get_mut(request)
            .unwrap()
            .expires = Instant::now() - Duration::from_secs(1);
    }
    pub async fn start(
        &self,
        repo: &Repository,
        binding: &str,
    ) -> Result<serde_json::Value, Error> {
        let config = repo.github_configuration().await?;
        let request = format!("{STATE_PREFIX}{}", random()?);
        let verifier = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let url = reqwest::Url::parse_with_params(
            &self.authorize,
            [
                ("client_id", config.client_id.as_str()),
                ("redirect_uri", self.callback.as_str()),
                ("scope", "user:email"),
                ("state", request.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_err(|_| unavailable())?;
        self.attempts.lock().unwrap().insert(
            request.clone(),
            Attempt {
                binding: binding.into(),
                expires: Instant::now() + LIFETIME,
                verifier,
                callback: self.callback.clone(),
                config: config.fingerprint(),
                progress: Progress::Pending,
            },
        );
        let attempts = Arc::downgrade(&self.attempts);
        let key = request.clone();
        tokio::spawn(async move {
            tokio::time::sleep(LIFETIME).await;
            if let Some(attempts) = attempts.upgrade() {
                attempts.lock().unwrap().remove(&key);
            }
        });
        Ok(serde_json::json!({"request":request,"url":url.as_str()}))
    }
    pub async fn callback(
        &self,
        repo: &Repository,
        state: &str,
        code: Option<&str>,
    ) -> Result<(), Error> {
        let (verifier, callback, fingerprint, expires) = {
            let mut attempts = self.attempts.lock().unwrap();
            let attempt = attempts
                .get_mut(state)
                .filter(|a| a.expires > Instant::now() && matches!(a.progress, Progress::Pending))
                .ok_or_else(invalid)?;
            attempt.progress = Progress::Exchanging;
            (
                std::mem::take(&mut attempt.verifier),
                attempt.callback.clone(),
                attempt.config.clone(),
                attempt.expires,
            )
        };
        let exchange = async {
            let code = code.filter(|c| !c.is_empty()).ok_or_else(unavailable)?;
            let config = repo.github_configuration().await?;
            if config.fingerprint() != fingerprint {
                return Err(invalid());
            }
            self.exchange(&config, &callback, &verifier, code).await
        };
        let result = tokio::time::timeout_at(tokio::time::Instant::from_std(expires), exchange)
            .await
            .unwrap_or_else(|_| Err(invalid()));
        let mut attempts = self.attempts.lock().unwrap();
        let attempt = attempts
            .get_mut(state)
            .filter(|a| a.expires > Instant::now())
            .ok_or_else(invalid)?;
        attempt.progress = match result {
            Ok(identity) => Progress::Ready(Box::new(identity)),
            Err(_) => Progress::Failed,
        };
        Ok(())
    }
    async fn exchange(
        &self,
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
        let token: Token = self
            .client
            .post(&self.token)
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
        let identity: Identity = self
            .client
            .get(format!("{}/user", self.api))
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
            self.client
                .get(format!("{}/user/emails", self.api))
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
    pub async fn finish(
        &self,
        repo: &Repository,
        binding: &str,
        request: &str,
    ) -> Result<Completion, Error> {
        let config = match repo.github_configuration().await {
            Ok(config) => config,
            Err(error) => {
                self.cancel(binding, request);
                return Err(error.into());
            }
        };
        let mut attempts = self.attempts.lock().unwrap();
        let attempt = attempts
            .get(request)
            .filter(|a| a.binding == binding && a.expires > Instant::now())
            .ok_or_else(invalid)?;
        if attempt.config != config.fingerprint() {
            attempts.remove(request);
            return Err(invalid());
        }
        match attempt.progress {
            Progress::Pending | Progress::Exchanging => Ok(Completion::Pending),
            _ => match attempts.remove(request).unwrap().progress {
                Progress::Ready(identity) => Ok(Completion::Verified(identity)),
                _ => Err(unavailable()),
            },
        }
    }
    pub fn cancel(&self, binding: &str, request: &str) {
        let mut attempts = self.attempts.lock().unwrap();
        if attempts.get(request).is_some_and(|a| a.binding == binding) {
            attempts.remove(request);
        }
    }
}
