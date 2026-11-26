//! Shared OAuth attempt lifecycle. Provider exchanges never accept browser-supplied tokens.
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Github,
    Google,
    Oidc,
}
impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Google => "google",
            Self::Oidc => "oidc",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "github" => Some(Self::Github),
            "google" => Some(Self::Google),
            "oidc" => Some(Self::Oidc),
            _ => None,
        }
    }
}
#[derive(Clone)]
pub enum Verified {
    Github(crate::github::Verified),
    Google(crate::google::Verified),
    Oidc(crate::oidc::Verified),
}

const LIFETIME: Duration = Duration::from_secs(300);
#[derive(Clone, Serialize)]
pub struct Config {
    pub client_id: String,
    pub secret: String,
    pub parameters: std::collections::BTreeMap<String, String>,
    pub oidc: Option<crate::oidc::Configuration>,
}
impl Config {
    fn fingerprint(&self) -> Vec<u8> {
        Sha256::digest(serde_json::to_vec(self).expect("OAuth configuration serialization"))
            .to_vec()
    }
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
    nonce: String,
    callback: String,
    config: Vec<u8>,
    progress: Progress,
}
#[derive(Clone)]
pub struct Service {
    provider: Provider,
    attempts: Arc<Mutex<HashMap<String, Attempt>>>,
    client: reqwest::Client,
    authorize: String,
    token: String,
    api: String,
    callback: String,
}
pub enum Action<'a> {
    Start,
    Finish(&'a str),
    Cancel(&'a str),
}
#[derive(Default, Serialize, Deserialize)]
pub struct Authorization {
    #[serde(default)]
    pub request: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub pending: bool,
}
#[derive(Deserialize)]
pub struct AccountAuthorization {
    #[serde(flatten)]
    pub settings: crate::read_model::AccountSettings,
    pub authorization: Option<Authorization>,
}
pub enum Completion {
    Pending,
    Verified(Box<Verified>),
}
fn invalid() -> Error {
    (
        StatusCode::FORBIDDEN,
        "Provider authorization expired or does not belong to this session. Start again.".into(),
    )
}
pub(super) fn unavailable() -> Error {
    (
        StatusCode::FAILED_DEPENDENCY,
        "Provider authorization could not be completed. Start again.".into(),
    )
}
fn random() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
impl Service {
    pub fn new(main_url: &str, provider: Provider) -> Self {
        Self {
            provider,
            attempts: Default::default(),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .user_agent("Sandstorm Rust shell")
                .build()
                .expect("OAuth HTTP client"),
            authorize: match provider {
                Provider::Github => "https://github.com/login/oauth/authorize",
                Provider::Google => "https://accounts.google.com/o/oauth2/auth",
                Provider::Oidc => "",
            }
            .into(),
            token: match provider {
                Provider::Github => "https://github.com/login/oauth/access_token",
                Provider::Google => "https://oauth2.googleapis.com/token",
                Provider::Oidc => "",
            }
            .into(),
            api: match provider {
                Provider::Github => "https://api.github.com",
                Provider::Google => "https://www.googleapis.com/oauth2/v1",
                Provider::Oidc => "",
            }
            .into(),
            callback: format!(
                "{}/_oauth/{}",
                main_url.trim_end_matches('/'),
                provider.name()
            ),
        }
    }
    #[cfg(test)]
    pub fn test_provider(base: &str, provider: Provider) -> Self {
        let mut service = Self::new("https://main.test", provider);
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
    pub async fn start(&self, repo: &Repository, binding: &str) -> Result<Authorization, Error> {
        let config = repo.oauth_configuration(self.provider).await?;
        let request = format!("rust_{}_{}", self.provider.name(), random()?);
        let verifier = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let nonce = if self.provider == Provider::Oidc {
            random()?
        } else {
            String::new()
        };
        let mut parameters = config.parameters.clone();
        let oidc = config.oidc.as_ref();
        let oidc_scopes = oidc
            .map(|config| config.scopes.join(" "))
            .unwrap_or_default();
        if self.provider == Provider::Oidc {
            parameters.insert("response_type".into(), "code".into());
            parameters.insert("nonce".into(), nonce.clone());
        }
        if self.provider == Provider::Google {
            parameters.insert("response_type".into(), "code".into());
        }
        for (key, value) in [
            ("client_id", config.client_id.as_str()),
            ("redirect_uri", self.callback.as_str()),
            (
                "scope",
                match self.provider {
                    Provider::Github => "user:email",
                    Provider::Google => "email profile",
                    Provider::Oidc => &oidc_scopes,
                },
            ),
            ("state", request.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ] {
            parameters.insert(key.into(), value.into());
        }
        let endpoint = match oidc {
            Some(oidc) => oidc.metadata.authorization_endpoint().url().as_str(),
            None => &self.authorize,
        };
        let mut url = reqwest::Url::parse(endpoint).map_err(|_| unavailable())?;
        let mut query: std::collections::BTreeMap<String, String> =
            url.query_pairs().into_owned().collect();
        query.extend(parameters);
        url.set_query(None);
        url.query_pairs_mut().extend_pairs(query);
        self.attempts.lock().unwrap().insert(
            request.clone(),
            Attempt {
                binding: binding.into(),
                expires: Instant::now() + LIFETIME,
                verifier,
                nonce,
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
        Ok(Authorization {
            request,
            url: url.into(),
            pending: false,
        })
    }
    pub async fn callback(
        &self,
        repo: &Repository,
        state: &str,
        code: Option<&str>,
    ) -> Result<(), Error> {
        let (verifier, nonce, callback, fingerprint, expires) = {
            let mut attempts = self.attempts.lock().unwrap();
            let attempt = attempts
                .get_mut(state)
                .filter(|a| a.expires > Instant::now() && matches!(a.progress, Progress::Pending))
                .ok_or_else(invalid)?;
            attempt.progress = Progress::Exchanging;
            (
                std::mem::take(&mut attempt.verifier),
                std::mem::take(&mut attempt.nonce),
                attempt.callback.clone(),
                attempt.config.clone(),
                attempt.expires,
            )
        };
        let exchange = async {
            let code = code.filter(|c| !c.is_empty()).ok_or_else(unavailable)?;
            let config = repo.oauth_configuration(self.provider).await?;
            if config.fingerprint() != fingerprint {
                return Err(invalid());
            }
            match self.provider {
                Provider::Github => crate::github::exchange(
                    &self.client,
                    &self.token,
                    &self.api,
                    &config,
                    &callback,
                    &verifier,
                    code,
                )
                .await
                .map(Verified::Github),
                Provider::Google => crate::google::exchange(
                    &self.client,
                    &self.token,
                    &self.api,
                    &config,
                    &callback,
                    &verifier,
                    code,
                )
                .await
                .map(Verified::Google),
                Provider::Oidc => {
                    crate::oidc::exchange(&self.client, &config, &callback, &verifier, &nonce, code)
                        .await
                        .map(Verified::Oidc)
                }
            }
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
    pub async fn finish(
        &self,
        repo: &Repository,
        binding: &str,
        request: &str,
    ) -> Result<Completion, Error> {
        let config = match repo.oauth_configuration(self.provider).await {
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
