//! Certificate administration through the existing local shell-cli capability.
mod dns;
mod dns_http;
mod renewal;
use crate::{repository::Repository, sandstorm_capnp::backend_capnp::shell_cli};
use axum::{
    body::{to_bytes, Body, Bytes},
    http::{Request, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use instant_acme::{Account, BodyWrapper, BytesResponse, HttpClient, NewAccount};
use mongodb::bson::doc;
use p256::{elliptic_curve::sec1::ToSec1Point, pkcs8::DecodePrivateKey, SecretKey};
pub(crate) use renewal::{renewal_time, schedule};
use std::{future::Future, pin::Pin, rc::Rc, sync::Arc, time::Duration};

pub(crate) struct Cli(pub Arc<Repository>);

fn failed(message: &'static str) -> capnp::Error {
    capnp::Error::failed(message.into())
}

// Use the same trust roots for the directory and all URLs it supplies.
// A CA response can contain account identifiers. Keep its contents out of RPC errors.
struct Transport(reqwest::Client);
impl HttpClient for Transport {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let response = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(reqwest::Body::wrap(body))
                .send()
                .await
                .map_err(|_| instant_acme::Error::Str("ACME connection failed"))?;
            let response: Response<reqwest::Body> = response.into();
            let (parts, body) = response.into_parts();
            let bytes = to_bytes(Body::new(body), 1024 * 1024)
                .await
                .map_err(|_| instant_acme::Error::Str("invalid ACME response"))?;
            Ok(Response::from_parts(parts, Body::from(bytes)).into())
        })
    }
}

fn builder() -> capnp::Result<instant_acme::AccountBuilder> {
    let client = crate::tls::certificate_client()
        .map_err(|_| failed("Invalid certificate authority bundle"))?
        .timeout(Duration::from_secs(30));
    Ok(Account::builder_with_http(Box::new(Transport(
        client
            .build()
            .map_err(|_| failed("Could not initialize ACME client"))?,
    ))))
}

fn jwk(secret: &SecretKey) -> mongodb::bson::Document {
    let point = secret.public_key().to_sec1_point(false);
    // An uncompressed point derived from a private scalar always has both coordinates.
    doc! {"kty":"EC","crv":"P-256","x":URL_SAFE_NO_PAD.encode(point.x().unwrap()),
    "y":URL_SAFE_NO_PAD.encode(point.y().unwrap()), "d":URL_SAFE_NO_PAD.encode(secret.to_bytes())}
}

fn https_url(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.fragment().is_none()
            && url.password().is_none()
            && url.username().is_empty()
    })
}

impl shell_cli::Server for Cli {
    async fn set_acme_challenge(
        self: Rc<Self>,
        params: shell_cli::SetAcmeChallengeParams,
        _: shell_cli::SetAcmeChallengeResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let name = p.get_module()?.to_str()?.to_owned();
        let options: serde_json::Value = serde_json::from_str(p.get_options()?.to_str()?)
            .map_err(|_| failed("Invalid JSON for DNS provider options"))?;
        dns::configured_provider(name.clone(), options.clone()).await?;
        self.0
            .store_acme_challenge(&name, &options)
            .await
            .map_err(|_| failed("Could not save DNS provider configuration"))
    }

    async fn install_certificate(
        self: Rc<Self>,
        params: shell_cli::InstallCertificateParams,
        _: shell_cli::InstallCertificateResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        renewal::install(&self.0, p.get_chain()?.to_str()?, p.get_key()?.to_str()?).await
    }

    async fn renew_certificate_now(
        self: Rc<Self>,
        _: shell_cli::RenewCertificateNowParams,
        _: shell_cli::RenewCertificateNowResults,
    ) -> capnp::Result<()> {
        // The local CLI may disconnect while DNS is propagating. Finish validation and cleanup.
        tokio::task::spawn_local(renewal::renew(self.0.clone(), None))
            .await
            .map_err(|_| failed("Certificate renewal interrupted"))?
    }
    async fn create_acme_account(
        self: Rc<Self>,
        params: shell_cli::CreateAcmeAccountParams,
        _: shell_cli::CreateAcmeAccountResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        if !p.get_agree_to_terms() {
            return Err(failed(
                "Accept the ACME provider terms before creating an account",
            ));
        }
        let email = p.get_email()?.to_str()?;
        if email.parse::<lettre::Address>().is_err() {
            return Err(failed("Invalid ACME contact email address"));
        }
        let directory = p.get_directory()?.to_str()?;
        if !https_url(directory) {
            return Err(failed("An HTTPS ACME directory URL is required"));
        }
        const MAILTO_ESCAPES: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
            .add(b'%')
            .add(b'?')
            .add(b'#')
            .add(b' ');
        let email_uri = percent_encoding::utf8_percent_encode(email, MAILTO_ESCAPES);
        let contact = format!("mailto:{email_uri}");
        let (account, credentials) = builder()?
            .create(
                &NewAccount {
                    contact: &[&contact],
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                directory.to_owned(),
                None,
            )
            .await
            .map_err(|_| failed("ACME account registration failed"))?;
        if !https_url(account.id()) {
            return Err(failed("The ACME provider returned an invalid account URL"));
        }
        let secret = SecretKey::from_pkcs8_der(credentials.private_key().secret_pkcs8_der())
            .map_err(|_| failed("Invalid ACME account key"))?;
        self.0
            .store_acme_account(doc! {"directory":directory,"email":email,
            "account":{"key":{"kid":account.id()}},"key":jwk(&secret)})
            .await
            .map_err(|_| failed("Could not save the registered ACME account"))
    }
}
