//! Browser certificate administration. The local shell-cli capability stays server-side.
use crate::{
    application_error::Error,
    repository::Repository,
    sandstorm_capnp::backend_capnp::shell_cli,
    shell_capnp::{admin_certificates as rpc, empty, result},
    workflow::failure,
};
use axum::http::StatusCode;
use std::{rc::Rc, sync::Arc, time::Duration};

pub(crate) struct Service(pub crate::session::Session);

#[derive(Default)]
pub(crate) struct Status {
    pub expires: i64,
    pub renew_at: i64,
    pub renewing: bool,
    pub has_account: bool,
    pub directory: String,
    pub email: String,
    pub provider: String,
}

pub(crate) fn managed_domain() -> Option<String> {
    std::env::var("RUST_SHELL_MANAGED_DOMAIN")
        .or_else(|_| std::env::var("RUST_SHELL_SANDCATS_DOMAIN"))
        .ok()
        .filter(|d| !d.is_empty())
}

fn invalid(message: &str) -> Error {
    (StatusCode::BAD_REQUEST, message.into())
}

fn https(address: &str) -> bool {
    reqwest::Url::parse(address).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
    })
}

fn directory_terms(bytes: &[u8]) -> Result<String, Error> {
    let bad = || invalid("The ACME service returned an invalid directory.");
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    if !json["newAccount"].as_str().is_some_and(https) {
        return Err(bad());
    }
    match &json["meta"]["termsOfService"] {
        serde_json::Value::Null => Ok(String::new()),
        serde_json::Value::String(s) if https(s) => Ok(s.clone()),
        _ => Err(bad()),
    }
}

async fn terms_url(directory: &str) -> Result<String, Error> {
    let unavailable = || {
        (
            StatusCode::FAILED_DEPENDENCY,
            "Could not read the ACME directory.".into(),
        )
    };
    if !https(directory) {
        return Err(invalid("Enter an HTTPS ACME directory URL."));
    }
    // Match registration's trust roots and transport policy for operator-selected CAs,
    // including ACME directories served on the local network.
    let mut response = crate::tls::certificate_client()
        .map_err(|_| unavailable())?
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| unavailable())?
        .get(directory)
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    directory_terms(&bytes)
}

struct CertificateCli {
    client: shell_cli::Client,
    connection: Option<capnp_rpc::RpcSystem<capnp_rpc::rpc_twoparty_capnp::Side>>,
}
impl CertificateCli {
    async fn call<T>(
        self,
        response: impl std::future::Future<Output = capnp::Result<T>>,
    ) -> capnp::Result<T> {
        match self.connection {
            Some(rpc) => tokio::select! {
                result = response => result,
                _ = rpc => Err(capnp::Error::disconnected("Primary certificate service disconnected".into())),
            },
            None => response.await,
        }
    }
}

impl Service {
    fn repo(&self) -> Result<&Arc<Repository>, Error> {
        self.0.repository.as_ref().ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Certificate administration requires the native repository.".into(),
            )
        })
    }
    async fn cli(&self) -> Result<CertificateCli, Error> {
        let repo = self.repo()?;
        repo.authorize_certificate_job(&self.0.token).await?;
        if let Some(path) = std::env::var_os("RUST_SHELL_PRIMARY_CLI") {
            use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
            use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
            let stream = tokio::net::UnixStream::connect(path).await.map_err(|_| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Primary certificate service is unavailable.".into(),
                )
            })?;
            let (reader, writer) = stream.into_split();
            let network = twoparty::VatNetwork::new(
                reader.compat(),
                writer.compat_write(),
                Side::Client,
                crate::transport::options(),
            );
            let mut rpc = RpcSystem::new(Box::new(network), None);
            let client = rpc.bootstrap(Side::Server);
            return Ok(CertificateCli {
                client,
                connection: Some(rpc),
            });
        }
        Ok(CertificateCli {
            client: capnp_rpc::new_client(crate::acme::Cli(repo.clone())),
            connection: None,
        })
    }
    async fn forget(&self, account: bool) -> Result<(), Error> {
        Ok(self
            .repo()?
            .forget_certificate_config(&self.0.token, account)
            .await?)
    }
}

fn finish(out: result::Builder<'_, empty::Owned>, res: Result<(), Error>) -> capnp::Result<()> {
    match res {
        Ok(()) => {
            out.init_value();
            Ok(())
        }
        Err(e) => failure(e, out.init_failure()),
    }
}

impl rpc::Server for Service {
    async fn read(
        self: Rc<Self>,
        _: rpc::ReadParams,
        mut results: rpc::ReadResults,
    ) -> capnp::Result<()> {
        let res: Result<Status, Error> =
            async { Ok(self.repo()?.certificate_status(&self.0.token).await?) }.await;
        let out = results.get().init_result();
        match res {
            Ok(status) => {
                let mut v = out.init_value();
                v.set_expires_millis(status.expires);
                v.set_renew_at_millis(status.renew_at);
                v.set_currently_renewing(status.renewing);
                v.set_has_account(status.has_account);
                v.set_directory(status.directory);
                v.set_email(status.email);
                v.set_provider(status.provider);
                if let Some(domain) = managed_domain() {
                    v.set_managed_domain(domain);
                }
                Ok(())
            }
            Err(e) => failure(e, out.init_failure()),
        }
    }

    async fn terms(
        self: Rc<Self>,
        params: rpc::TermsParams,
        mut results: rpc::TermsResults,
    ) -> capnp::Result<()> {
        let directory = params.get()?.get_directory()?.to_str()?;
        let res = async {
            let repo = self.repo()?;
            repo.certificate_admin(&self.0.token).await?;
            terms_url(directory).await
        }
        .await;
        let out = results.get().init_result();
        match res {
            Ok(url) => {
                out.init_value().set_url(url);
                Ok(())
            }
            Err(e) => failure(e, out.init_failure()),
        }
    }

    async fn create_account(
        self: Rc<Self>,
        params: rpc::CreateAccountParams,
        mut results: rpc::CreateAccountResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let directory = p.get_directory()?.to_str()?;
        let email = p.get_email()?.to_str()?;
        let res = async {
            let cli = self.cli().await?;
            let mut req = cli.client.create_acme_account_request();
            let mut args = req.get();
            args.set_directory(directory);
            args.set_email(email);
            args.set_agree_to_terms(p.get_agree_to_terms());
            cli.call(req.send().promise).await.map_err(|_| (
                StatusCode::FAILED_DEPENDENCY,
                "ACME registration failed. Check the directory, contact address and terms agreement.".into(),
            ))?;
            Ok(())
        }.await;
        finish(results.get().init_result(), res)
    }

    async fn forget_account(
        self: Rc<Self>,
        _: rpc::ForgetAccountParams,
        mut results: rpc::ForgetAccountResults,
    ) -> capnp::Result<()> {
        finish(results.get().init_result(), self.forget(true).await)
    }

    async fn configure_provider(
        self: Rc<Self>,
        params: rpc::ConfigureProviderParams,
        mut results: rpc::ConfigureProviderResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let provider = p.get_provider()?.to_str()?;
        let options = p.get_options()?.to_str()?;
        let res = async {
            let cli = self.cli().await?;
            if managed_domain().is_some() {
                return Err(invalid("DNS is managed by Sandcats."));
            }
            let mut req = cli.client.set_acme_challenge_request();
            req.get().set_module(provider);
            req.get().set_options(options);
            cli.call(req.send().promise).await.map_err(|_| {
                invalid("Could not configure the DNS provider. Check the provider and its JSON options.")
            })?;
            Ok(())
        }.await;
        finish(results.get().init_result(), res)
    }

    async fn forget_provider(
        self: Rc<Self>,
        _: rpc::ForgetProviderParams,
        mut results: rpc::ForgetProviderResults,
    ) -> capnp::Result<()> {
        finish(results.get().init_result(), self.forget(false).await)
    }

    async fn upload(
        self: Rc<Self>,
        params: rpc::UploadParams,
        mut results: rpc::UploadResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let chain = p.get_chain()?.to_str()?;
        let key = p.get_key()?.to_str()?;
        let res = async {
            let repo = self.repo()?;
            repo.authorize_certificate_job(&self.0.token).await?;
            let cli: shell_cli::Client = capnp_rpc::new_client(crate::acme::Cli(repo.clone()));
            let mut req = cli.install_certificate_request();
            req.get().set_chain(chain);
            req.get().set_key(key);
            req.send().promise.await.map_err(|_| {
                invalid("Certificate installation failed. Check the PEM chain, its validity and hostnames, and the matching private key.")
            })?;
            Ok(())
        }.await;
        finish(results.get().init_result(), res)
    }

    async fn renew(
        self: Rc<Self>,
        _: rpc::RenewParams,
        mut results: rpc::RenewResults,
    ) -> capnp::Result<()> {
        let res = async {
            let cli = self.cli().await?;
            let req = cli.client.renew_certificate_now_request();
            cli.call(req.send().promise).await.map_err(|_| (
                StatusCode::FAILED_DEPENDENCY,
                "Could not renew the certificate. Check renewal status, the ACME account and DNS provider.".into(),
            ))?;
            Ok(())
        }.await;
        finish(results.get().init_result(), res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_operator_selected_private_ca_urls() {
        assert!(https("https://127.0.0.1:14000/dir"));
        assert_eq!(
            directory_terms(br#"{"newAccount":"https://127.0.0.1:14000/new","meta":{"termsOfService":"https://localhost/terms"}}"#).unwrap(),
            "https://localhost/terms"
        );
        assert!(!https("http://127.0.0.1:14000/dir"));
    }

    #[test]
    fn terms_expose_only_the_optional_https_link() {
        assert_eq!(
            directory_terms(br#"{"newAccount":"https://ca.test/new","secret":"hidden"}"#).unwrap(),
            ""
        );
        assert_eq!(directory_terms(br#"{"newAccount":"https://ca.test/new","meta":{"termsOfService":"https://ca.test/terms"}}"#).unwrap(), "https://ca.test/terms");
        assert!(directory_terms(br#"{"newAccount":"https://ca.test/new","meta":{"termsOfService":"javascript:alert(1)"}}"#).is_err());
        assert!(directory_terms(b"{}").is_err());
    }
}
