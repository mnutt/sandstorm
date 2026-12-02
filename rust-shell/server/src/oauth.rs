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
    pub(crate) fn http_api(url: &reqwest::Url) -> Option<Self> {
        match url.origin().ascii_serialization().as_str() {
            "https://api.github.com" => Some(Self::Github),
            "https://apidata.googleusercontent.com" | "https://www.googleapis.com" => {
                Some(Self::Google)
            }
            _ => None,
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
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(serde_json::to_vec(self).expect("OAuth configuration serialization")).into()
    }
}
#[derive(Clone)]
pub(crate) enum HttpCredential {
    Bearer(String),
    Refresh(String),
}
#[derive(Clone)]
pub(crate) struct HttpProof {
    pub provider: Provider,
    pub config: [u8; 32],
    pub credential: HttpCredential,
}
enum Outcome {
    Identity(Box<Verified>),
    Http(HttpProof),
}
enum Progress {
    Pending,
    Exchanging,
    AwaitingBrowser { receipt: String, outcome: Outcome },
    Ready(Outcome),
    Failed,
}
struct Attempt {
    binding: String,
    browser: String,
    expires: Instant,
    verifier: String,
    nonce: String,
    callback: String,
    config: [u8; 32],
    progress: Progress,
    http: bool,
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
        self.begin(repo, binding, binding, None).await
    }
    pub(crate) async fn start_http(
        &self,
        repo: &Repository,
        binding: &str,
        browser: &str,
        scopes: &[String],
    ) -> Result<Authorization, Error> {
        if self.provider == Provider::Oidc {
            return Err(invalid());
        }
        self.begin(repo, binding, browser, Some(scopes)).await
    }
    async fn begin(
        &self,
        repo: &Repository,
        binding: &str,
        browser: &str,
        http_scopes: Option<&[String]>,
    ) -> Result<Authorization, Error> {
        let config = repo.oauth_configuration(self.provider).await?;
        let request = format!("rust_{}_{}", self.provider.name(), random()?);
        let verifier = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let nonce = if self.provider == Provider::Oidc {
            random()?
        } else {
            String::new()
        };
        let mut parameters = if http_scopes.is_some() {
            Default::default()
        } else {
            config.parameters.clone()
        };
        let requested = http_scopes.map(|scopes| scopes.join(" "));
        if requested.is_some() && self.provider == Provider::Google {
            parameters.insert("access_type".into(), "offline".into());
            parameters.insert("prompt".into(), "consent".into());
        }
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
                requested.as_deref().unwrap_or(match self.provider {
                    Provider::Github => "user:email",
                    Provider::Google => "email profile",
                    Provider::Oidc => &oidc_scopes,
                }),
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
                browser: browser.into(),
                expires: Instant::now() + LIFETIME,
                verifier,
                nonce,
                callback: self.callback.clone(),
                config: config.fingerprint(),
                progress: Progress::Pending,
                http: http_scopes.is_some(),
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
    ) -> Result<Option<String>, Error> {
        let (verifier, nonce, callback, fingerprint, expires, http) = {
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
                attempt.config,
                attempt.expires,
                attempt.http,
            )
        };
        let exchange = async {
            let code = code.filter(|c| !c.is_empty()).ok_or_else(unavailable)?;
            let config = repo.oauth_configuration(self.provider).await?;
            if config.fingerprint() != fingerprint {
                return Err(invalid());
            }
            if http {
                #[derive(Deserialize)]
                struct Token {
                    token_type: String,
                    access_token: String,
                    refresh_token: Option<String>,
                }
                let token: Token = exchange_code(
                    &self.client,
                    &self.token,
                    &config,
                    &callback,
                    &verifier,
                    code,
                )
                .await?;
                if !token.token_type.eq_ignore_ascii_case("bearer") || token.access_token.is_empty()
                {
                    return Err(unavailable());
                }
                return Ok(Outcome::Http(HttpProof {
                    provider: self.provider,
                    config: fingerprint,
                    credential: match token.refresh_token.filter(|s| !s.is_empty()) {
                        Some(value) => HttpCredential::Refresh(value),
                        None => HttpCredential::Bearer(token.access_token),
                    },
                }));
            }
            let identity = match self.provider {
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
            }?;
            Ok(Outcome::Identity(Box::new(identity)))
        };
        let result = tokio::time::timeout_at(tokio::time::Instant::from_std(expires), exchange)
            .await
            .unwrap_or_else(|_| Err(invalid()));
        let mut attempts = self.attempts.lock().unwrap();
        let attempt = attempts
            .get_mut(state)
            .filter(|a| a.expires > Instant::now())
            .ok_or_else(invalid)?;
        match result {
            Ok(outcome) => {
                let receipt = random().inspect_err(|_| attempt.progress = Progress::Failed)?;
                attempt.progress = Progress::AwaitingBrowser {
                    receipt: receipt.clone(),
                    outcome,
                };
                Ok(Some(receipt))
            }
            Err(_) => {
                attempt.progress = Progress::Failed;
                Ok(None)
            }
        }
    }

    pub(crate) fn confirm(
        &self,
        state: &str,
        receipt: &str,
        bindings: &[String],
    ) -> Result<(), Error> {
        let mut attempts = self.attempts.lock().unwrap();
        let attempt = attempts
            .get_mut(state)
            .filter(|a| a.expires > Instant::now())
            .ok_or_else(invalid)?;
        if !matches!(&attempt.progress, Progress::AwaitingBrowser { receipt: expected, .. } if receipt == expected)
        {
            return Err(invalid());
        }
        let Progress::AwaitingBrowser { outcome, .. } =
            std::mem::replace(&mut attempt.progress, Progress::Failed)
        else {
            unreachable!()
        };
        if !bindings.contains(&attempt.browser) {
            return Err(invalid());
        }
        attempt.progress = Progress::Ready(outcome);
        Ok(())
    }
    pub async fn finish(
        &self,
        _repo: &Repository,
        binding: &str,
        request: &str,
    ) -> Result<Completion, Error> {
        match self.take(binding, request, false)? {
            None => Ok(Completion::Pending),
            Some(Outcome::Identity(id)) => Ok(Completion::Verified(id)),
            _ => Err(invalid()),
        }
    }
    pub(crate) fn finish_http(
        &self,
        binding: &str,
        request: &str,
    ) -> Result<Option<HttpProof>, Error> {
        match self.take(binding, request, true)? {
            None => Ok(None),
            Some(Outcome::Http(credential)) => Ok(Some(credential)),
            _ => Err(invalid()),
        }
    }
    fn take(&self, binding: &str, request: &str, http: bool) -> Result<Option<Outcome>, Error> {
        let attempt = {
            let mut attempts = self.attempts.lock().unwrap();
            let attempt = attempts
                .get(request)
                .filter(|a| a.http == http && a.binding == binding && a.expires > Instant::now())
                .ok_or_else(invalid)?;
            if matches!(
                attempt.progress,
                Progress::Pending | Progress::Exchanging | Progress::AwaitingBrowser { .. }
            ) {
                return Ok(None);
            }
            attempts.remove(request).unwrap()
        };
        match attempt.progress {
            Progress::Ready(outcome) => Ok(Some(outcome)),
            _ => Err(unavailable()),
        }
    }
    pub fn cancel(&self, binding: &str, request: &str) {
        let mut attempts = self.attempts.lock().unwrap();
        if attempts.get(request).is_some_and(|a| a.binding == binding) {
            attempts.remove(request);
        }
    }
}

pub(super) async fn exchange_code<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    token_url: &str,
    config: &Config,
    callback: &str,
    verifier: &str,
    code: &str,
) -> Result<T, Error> {
    client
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
        .map_err(|_| unavailable())
}
