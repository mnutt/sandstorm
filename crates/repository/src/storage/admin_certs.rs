use mongodb::bson::DateTime;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use x509_parser::prelude::*;
#[derive(Default)]
pub struct Status {
    pub expires: i64,
    pub renew_at: i64,
    pub renewing: bool,
    pub has_account: bool,
    pub directory: String,
    pub email: String,
    pub provider: String,
}

pub fn managed_domain() -> Option<String> {
    std::env::var("RUST_SHELL_MANAGED_DOMAIN")
        .or_else(|_| std::env::var("RUST_SHELL_SANDCATS_DOMAIN"))
        .ok()
        .filter(|d| !d.is_empty())
}

pub fn renewal_time(chain: &str) -> capnp::Result<(DateTime, DateTime)> {
    let invalid = || capnp::Error::failed("Could not read TLS certificate validity".into());
    let leaf = CertificateDer::from_pem_slice(chain.as_bytes()).map_err(|_| invalid())?;
    let (_, cert) = X509Certificate::from_der(&leaf).map_err(|_| invalid())?;
    let end = cert.validity().not_after.timestamp() * 1000;
    let start = (cert.validity().not_before.timestamp() * 1000).max(end - 90 * 86_400_000);
    Ok((
        DateTime::from_millis(end),
        DateTime::from_millis(start + (end - start) * 2 / 3),
    ))
}
