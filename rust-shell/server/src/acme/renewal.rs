use super::dns::Dns;
use super::{builder, failed, https_url, jwk};
use crate::repository::Repository;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use instant_acme::{
    AuthorizationStatus, ChallengeType, Identifier, NewOrder, Order, OrderStatus, RetryPolicy,
};
use mongodb::bson::{doc, DateTime, Document};
use p256::{pkcs8::EncodePrivateKey, SecretKey};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::{sync::Arc, time::Duration};
use x509_parser::{extensions::GeneralName, prelude::*};

static RENEWAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn account(doc: Document) -> capnp::Result<instant_acme::Account> {
    let invalid = || failed("Invalid stored ACME account");
    let directory = doc.get_str("directory").map_err(|_| invalid())?;
    let kid = doc
        .get_document("account")
        .and_then(|v| v.get_document("key"))
        .and_then(|v| v.get_str("kid"))
        .map_err(|_| invalid())?;
    if !https_url(directory) || !https_url(kid) {
        return Err(invalid());
    }
    let key = doc.get_document("key").map_err(|_| invalid())?;
    let d = URL_SAFE_NO_PAD
        .decode(key.get_str("d").map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    let secret = SecretKey::from_slice(&d).map_err(|_| invalid())?;
    let expected = jwk(&secret);
    if ["kty", "crv", "x", "y", "d"]
        .iter()
        .any(|field| key.get(*field) != expected.get(*field))
    {
        return Err(invalid());
    }
    let der = secret.to_pkcs8_der().map_err(|_| invalid())?;
    builder()?
        .from_parts(
            kid.to_owned(),
            PrivatePkcs8KeyDer::from(der.as_bytes().to_vec()),
            directory.to_owned(),
        )
        .await
        .map_err(|_| failed("Could not open the configured ACME directory"))
}

fn names(base: &str, wildcard: &str) -> capnp::Result<Vec<String>> {
    let base = reqwest::Url::parse(base).map_err(|_| failed("Invalid BASE_URL"))?;
    let host = base
        .domain()
        .ok_or_else(|| failed("Certificate issuance requires a DNS hostname"))?;
    let pattern = reqwest::Url::parse(&format!("https://{wildcard}"))
        .map_err(|_| failed("Invalid WILDCARD_HOST"))?;
    let wildcard = pattern
        .domain()
        .ok_or_else(|| failed("Invalid WILDCARD_HOST"))?;
    // TLS wildcards cover a whole leftmost label, including grain hosts with a fixed prefix.
    let (_, suffix) = wildcard
        .split_once('.')
        .filter(|(label, suffix)| {
            label.matches('*').count() == 1 && !suffix.is_empty() && !suffix.contains('*')
        })
        .ok_or_else(|| failed("Certificate issuance requires a wildcard DNS domain"))?;
    let mut names = vec![format!("*.{suffix}")];
    if !host.split_once('.').is_some_and(|(_, tail)| tail == suffix) {
        names.push(host.to_owned());
    }
    Ok(names)
}

async fn authorize(
    repo: &Repository,
    provider: &Document,
    order: &mut Order,
    dns: &mut Dns,
    names: &[String],
) -> capnp::Result<()> {
    // Challenge handles borrow their authorization until they are dropped. Re-open the
    // cached authorization by URL for polling after notifying the CA.
    loop {
        let mut current = None;
        let mut authorizations = order.authorizations();
        while let Some(response) = authorizations.next().await {
            let mut auth = response.map_err(|_| failed("Could not fetch ACME authorization"))?;
            if !names.contains(&auth.identifier().to_string()) {
                return Err(failed("Unexpected challenge hostname"));
            }
            match auth.status {
                AuthorizationStatus::Valid => continue,
                AuthorizationStatus::Pending => (),
                _ => return Err(failed("ACME authorization is unavailable")),
            }
            let url = auth.url().to_owned();
            let mut challenge = auth
                .challenge(ChallengeType::Dns01)
                .ok_or_else(|| failed("ACME DNS challenge is unavailable"))?;
            let Identifier::Dns(host) = challenge.identifier().identifier else {
                return Err(failed("Unexpected challenge identifier"));
            };
            let host = host.clone();
            let value = challenge.key_authorization().dns_value();
            let zone = dns.zone(&host).await?;
            repo.record_dns_cleanup(provider, &zone, &host, &value)
                .await
                .map_err(|_| failed("Could not reserve DNS challenge cleanup"))?;
            let result = async {
                dns.challenge(&host, &value, false)
                    .await
                    .map_err(|_| failed("Could not publish ACME DNS challenge"))?;
                challenge
                    .set_ready()
                    .await
                    .map_err(|_| failed("ACME challenge validation failed"))
            }
            .await;
            current = Some((url, host, value, result));
            break;
        }
        let Some((url, host, value, started)) = current else {
            break;
        };
        // Wildcard and apex can share one TXT name. Hold this value until the CA verifies it.
        let result = match started {
            Ok(()) => tokio::time::timeout(Duration::from_secs(300), await_validation(order, &url))
                .await
                .unwrap_or_else(|_| Err(failed("ACME authorization timed out"))),
            Err(e) => Err(e),
        };
        // A provider may apply the write even if its reply was lost.
        if dns.challenge(&host, &value, true).await.is_err() {
            eprintln!("DNS challenge cleanup is pending for {host}");
        } else {
            repo.finish_dns_cleanup(&host, &value)
                .await
                .map_err(|_| failed("Could not acknowledge DNS cleanup"))?;
        }
        result?;
    }
    let retry = RetryPolicy::new().timeout(Duration::from_secs(300));
    if order
        .poll_ready(&retry)
        .await
        .map_err(|_| failed("ACME order authorization failed"))?
        != OrderStatus::Ready
    {
        return Err(failed("ACME order is not ready"));
    }
    Ok(())
}

async fn await_validation(order: &mut Order, url: &str) -> capnp::Result<()> {
    let mut authorizations = order.authorizations();
    while let Some(response) = authorizations.next().await {
        let mut auth = response.map_err(|_| failed("Could not fetch ACME authorization"))?;
        if auth.url() != url {
            continue;
        }
        let mut delay = Duration::from_secs(1);
        loop {
            match auth
                .refresh()
                .await
                .map_err(|_| failed("Could not refresh ACME authorization"))?
                .status
            {
                AuthorizationStatus::Valid => return Ok(()),
                AuthorizationStatus::Pending => (),
                _ => return Err(failed("ACME authorization failed")),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(10));
        }
    }
    Err(failed("ACME authorization disappeared"))
}

fn validate(chain: &str, key: &str, names: &[String]) -> capnp::Result<()> {
    let invalid = || failed("Received an invalid TLS certificate or a mismatched private key");
    let certs: Vec<_> = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|_| invalid())?;
    let leaf = certs.first().ok_or_else(invalid)?;
    let (remaining, parsed) = X509Certificate::from_der(leaf).map_err(|_| invalid())?;
    if !remaining.is_empty() {
        return Err(invalid());
    }
    let mut child = parsed.clone();
    for der in certs.iter().skip(1) {
        let (remaining, issuer) = X509Certificate::from_der(der).map_err(|_| invalid())?;
        if !remaining.is_empty()
            || !issuer.validity().is_valid()
            || !issuer.is_ca()
            || child.issuer() != issuer.subject()
            || child.verify_signature(Some(issuer.public_key())).is_err()
        {
            return Err(invalid());
        }
        child = issuer;
    }
    let san = parsed
        .subject_alternative_name()
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    if !parsed.validity().is_valid()
        || !names.iter().all(|name| {
            san.value
                .general_names
                .iter()
                .any(|n| matches!(n, GeneralName::DNSName(d) if name.eq_ignore_ascii_case(d)))
        })
    {
        return Err(invalid());
    }
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|_| invalid())?;
    rustls::sign::CertifiedKey::from_der(certs, key, &rustls::crypto::ring::default_provider())
        .map_err(|_| invalid())?;
    Ok(())
}

async fn recover_dns(repo: &Repository) -> capnp::Result<()> {
    let invalid = || failed("Invalid DNS cleanup record");
    if let Some(job) = repo
        .pending_dns_cleanup()
        .await
        .map_err(|_| failed("Could not read DNS cleanup record"))?
    {
        let host = job.get_str("host").map_err(|_| invalid())?;
        let value = job.get_str("txt").map_err(|_| invalid())?;
        let mut dns = Dns::load(job.get_document("provider").map_err(|_| invalid())?).await?;
        dns.restore_zone(host, job.get_str("zone").map_err(|_| invalid())?);
        dns.retry_removal(host, value).await?;
        repo.finish_dns_cleanup(host, value)
            .await
            .map_err(|_| failed("Could not acknowledge DNS cleanup"))?;
    }
    Ok(())
}

pub(super) async fn renew(repo: Arc<Repository>, expected: Option<&str>) -> capnp::Result<()> {
    let _lock = RENEWAL
        .try_lock()
        .map_err(|_| failed("A certificate renewal is already running"))?;
    let old = repo
        .tls_keys("")
        .await
        .map_err(|_| failed("Could not read existing TLS certificate"))?;
    if expected.is_some_and(|version| old.version != version) {
        return Ok(());
    }
    repo.tls_status(doc! {"value.currentlyRenewing":true})
        .await
        .map_err(|_| failed("Could not set TLS renewal status"))?;
    let result = async {
        recover_dns(&repo).await?;
        issue(&repo, &old).await
    }
    .await;
    let cleared = repo
        .tls_status(doc! {"value.currentlyRenewing":false})
        .await;
    result.and(cleared.map_err(|_| failed("Could not clear TLS renewal status")))
}

// RSA generation is CPU-intensive and must not occupy the capability event loop.
fn csr(names: Vec<String>) -> capnp::Result<(Vec<u8>, String)> {
    use rsa::Generate;
    let err = || failed("Could not generate the TLS key and certificate request");
    let secret = rsa::PrivateKey::try_generate()
        .map_err(|_| err())?
        .to_pkcs8_der()
        .map_err(|_| err())?;
    let key = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
        &PrivatePkcs8KeyDer::from(secret.as_bytes()),
        &rcgen::PKCS_RSA_SHA256,
    )
    .map_err(|_| err())?;
    let mut params = rcgen::CertificateParams::new(names).map_err(|_| err())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    let csr = params.serialize_request(&key).map_err(|_| err())?;
    Ok((csr.der().to_vec(), key.serialize_pem()))
}

fn configured_names() -> capnp::Result<(String, Vec<String>)> {
    let base = std::env::var("RUST_SHELL_MAIN_URL").map_err(|_| failed("Missing BASE_URL"))?;
    let wildcard =
        std::env::var("RUST_SHELL_WILDCARD_HOST").map_err(|_| failed("Missing WILDCARD_HOST"))?;
    let subjects = names(&base, &wildcard)?;
    Ok((base, subjects))
}

pub(super) async fn install(repo: &Repository, chain: &str, key: &str) -> capnp::Result<()> {
    let old = repo
        .certificate_record()
        .await
        .map_err(|_| failed("Could not read existing TLS certificate"))?;
    let (_, names) = configured_names()?;
    validate(chain, key, &names)?;
    repo.install_certificate(old, key, chain)
        .await
        .map_err(|_| failed("Could not replace the current TLS certificate"))
}

// Renewal replaces the single gateway certificate. Preserve DNS names that
// an administrator included when installing the current leaf.
fn renewal_names(mut names: Vec<String>, chain: &str) -> capnp::Result<Vec<String>> {
    if chain.is_empty() {
        return Ok(names);
    }
    let invalid = || failed("Could not read the existing TLS certificate names");
    let leaf = CertificateDer::from_pem_slice(chain.as_bytes()).map_err(|_| invalid())?;
    let (_, parsed) = X509Certificate::from_der(&leaf).map_err(|_| invalid())?;
    let Some(san) = parsed.subject_alternative_name().map_err(|_| invalid())? else {
        return Ok(names);
    };
    for entry in &san.value.general_names {
        let GeneralName::DNSName(name) = entry else {
            continue;
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_ascii_lowercase());
        }
    }
    Ok(names)
}

async fn issue(repo: &Repository, old: &crate::repository::TlsKeys) -> capnp::Result<()> {
    let saved = repo
        .acme_account()
        .await
        .map_err(|_| failed("Could not read ACME account"))?
        .ok_or_else(|| failed("Configure an ACME account before renewing"))?;
    let (base, configured) = configured_names()?;
    let names = renewal_names(configured, &old.cert_chain)?;
    let provider = Dns::configuration(repo, &base).await?;
    let mut dns = Dns::load(&provider).await?;
    let ids: Vec<_> = names.iter().cloned().map(Identifier::Dns).collect();
    let mut order = account(saved)
        .await?
        .new_order(&NewOrder::new(&ids))
        .await
        .map_err(|_| failed("Could not create ACME certificate order"))?;
    authorize(repo, &provider, &mut order, &mut dns, &names).await?;
    let subjects = names.clone();
    let (csr, key) = tokio::task::spawn_blocking(move || csr(subjects))
        .await
        .map_err(|_| failed("TLS key generation interrupted"))??;
    order
        .finalize_csr(&csr)
        .await
        .map_err(|_| failed("Could not finalize ACME certificate order"))?;
    let chain = order
        .poll_certificate(&RetryPolicy::new().timeout(Duration::from_secs(300)))
        .await
        .map_err(|_| failed("Could not retrieve issued certificate"))?;
    validate(&chain, &key, &names)?;
    repo.publish_certificate(old, &key, &chain)
        .await
        .map_err(|_| failed("Could not replace the current TLS certificate"))
}

pub(crate) fn renewal_time(chain: &str) -> capnp::Result<(DateTime, DateTime)> {
    let invalid = || failed("Could not read TLS certificate validity");
    let leaf = CertificateDer::from_pem_slice(chain.as_bytes()).map_err(|_| invalid())?;
    let (_, cert) = X509Certificate::from_der(&leaf).map_err(|_| invalid())?;
    let end = cert.validity().not_after.timestamp() * 1000;
    let start = (cert.validity().not_before.timestamp() * 1000).max(end - 90 * 86_400_000);
    Ok((
        DateTime::from_millis(end),
        DateTime::from_millis(start + (end - start) * 2 / 3),
    ))
}

pub(crate) async fn schedule(repo: Arc<Repository>) {
    const RETRY: Duration = Duration::from_secs(6 * 3600);
    let cleanup_repo = repo.clone();
    tokio::task::spawn_local(async move {
        loop {
            {
                let _lock = RENEWAL.lock().await;
                if recover_dns(&cleanup_repo).await.is_err() {
                    eprintln!("Could not finish pending DNS challenge cleanup; will retry");
                }
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
    // Recover the status left by an interrupted process without racing a manual renewal.
    {
        let _lock = RENEWAL.lock().await;
        if repo
            .tls_status(doc! {"value.currentlyRenewing":false})
            .await
            .is_err()
        {
            eprintln!("Could not reset TLS renewal status");
        }
    }
    loop {
        let Ok(keys) = repo.tls_keys("").await else {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        let delay = match renewal_time(&keys.cert_chain) {
            Ok((expires, at)) => {
                if repo
                    .tls_status(doc! {"value.expires":expires,"value.renewAt":at})
                    .await
                    .is_err()
                {
                    Duration::from_secs(5)
                } else if let Ok(delay) = at
                    .to_system_time()
                    .duration_since(std::time::SystemTime::now())
                {
                    delay.min(Duration::from_secs(7 * 86400))
                } else {
                    if let Err(error) = renew(repo.clone(), Some(&keys.version)).await {
                        eprintln!("Certificate renewal failed: {}", error.extra);
                    }
                    RETRY
                }
            }
            Err(_) if keys.cert_chain.is_empty() => {
                if repo.clear_certificate_dates().await.is_err() {
                    Duration::from_secs(5)
                } else {
                    Duration::from_secs(7 * 86400)
                }
            }
            Err(_) => {
                eprintln!("Could not read TLS certificate validity");
                RETRY
            }
        };
        // Wake immediately when a certificate is removed, installed, or manually replaced.
        tokio::select! {
            _ = tokio::time::sleep(delay) => (),
            changed = repo.tls_keys(&keys.version) => {
                if changed.is_err() { tokio::time::sleep(Duration::from_secs(5)).await; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_supplied_certificate_issuers() {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca = || {
            let mut params = CertificateParams::new(Vec::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let key = KeyPair::generate().unwrap();
            (
                params.self_signed(&key).unwrap().pem(),
                Issuer::new(params, key),
            )
        };
        let (root, issuer) = ca();
        let names = vec!["private.test".to_string()];
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(names.clone())
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap()
            .pem();
        let key = key.serialize_pem();
        validate(&format!("{leaf}{root}"), &key, &names).unwrap();
        assert!(validate(&format!("{leaf}{}", ca().0), &key, &names).is_err());
        assert!(validate(&format!("{root}{leaf}"), &key, &names).is_err());
    }

    #[test]
    fn renewal_preserves_additional_dns_names_from_the_installed_leaf() {
        let installed = rcgen::generate_simple_self_signed(vec![
            "Shell.Test".into(),
            "customer.test".into(),
            "*.other.test".into(),
        ])
        .unwrap();
        let configured = vec!["shell.test".to_owned(), "*.grain.test".to_owned()];
        assert_eq!(renewal_names(configured.clone(), "").unwrap(), configured);
        let required = renewal_names(configured.clone(), &installed.cert.pem()).unwrap();
        assert_eq!(
            required,
            [
                "shell.test",
                "*.grain.test",
                "customer.test",
                "*.other.test"
            ]
        );
        let partial = rcgen::generate_simple_self_signed(configured).unwrap();
        assert!(validate(
            &partial.cert.pem(),
            &partial.signing_key.serialize_pem(),
            &required
        )
        .is_err());
        let complete = rcgen::generate_simple_self_signed(required.clone()).unwrap();
        validate(
            &complete.cert.pem(),
            &complete.signing_key.serialize_pem(),
            &required,
        )
        .unwrap();
    }
    #[test]
    fn requests_the_primary_hostname_only_if_the_wildcard_does_not_cover_it() {
        assert_eq!(
            names("https://example.test:443", "*.example.test:443").unwrap(),
            ["*.example.test", "example.test"]
        );
        assert_eq!(
            names("https://example.test", "ss-*.example.test").unwrap(),
            ["*.example.test", "example.test"]
        );
        assert!(names("https://example.test", "grain.*.example.test").is_err());
        assert_eq!(
            names("https://www.example.test", "*.example.test").unwrap(),
            ["*.example.test"]
        );
        assert_eq!(
            names("https://www.sub.example.test", "*.example.test")
                .unwrap()
                .len(),
            2
        );
    }
}
