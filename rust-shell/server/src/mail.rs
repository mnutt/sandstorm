//! SMTP transport and orchestration. No automatic retry after an uncertain send.
use crate::{application_error::Error, domain::MailSettings, session::Session};
use axum::http::StatusCode;
use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::{
        authentication::Credentials,
        client::{Certificate, Tls, TlsParameters},
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use std::time::Duration;
const FAILURE: &str = "Could not send the email. Ask the server administrator to check outgoing SMTP settings, then try again.";
fn failure() -> Error {
    (StatusCode::FAILED_DEPENDENCY, FAILURE.into())
}
pub(crate) fn code() -> Result<String, Error> {
    crate::repository::random_id(12).map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not create a verification code.".into(),
        )
    })
}

pub(crate) fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!#$%&’*+/=?^_`{|}~-".contains(c))
        && !domain.is_empty()
        && domain.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}
fn unescape(value: &str) -> Result<String, Error> {
    let mut result = Vec::new();
    let mut chars = value.bytes();
    while let Some(c) = chars.next() {
        if c == b'%' {
            let high = chars
                .next()
                .and_then(|b| (b as char).to_digit(16))
                .ok_or_else(failure)?;
            let low = chars
                .next()
                .and_then(|b| (b as char).to_digit(16))
                .ok_or_else(failure)?;
            result.push((high * 16 + low) as u8);
        } else {
            result.push(c);
        }
    }
    String::from_utf8(result).map_err(|_| failure())
}
fn relay_hostname(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|addr| addr.strip_suffix(']'))
        .unwrap_or(host)
}

pub(crate) fn configuration(
    mut config: MailSettings,
    mail_url: Option<&str>,
) -> Result<MailSettings, Error> {
    let legacy_default = config.secure.is_none()
        && config.ca_pem.is_empty()
        && config.hostname == "localhost"
        && config.port == 25
        && config.username.is_empty()
        && config.password.is_empty();
    let use_url = config.hostname.is_empty() || legacy_default;
    if let Some(raw) = mail_url.filter(|_| use_url || config.secure.is_none()) {
        let parsed = (|| {
            let url = reqwest::Url::parse(raw).map_err(|_| failure())?;
            let secure = match url.scheme() {
                "smtp" => false,
                "smtps" => true,
                _ => return Err(failure()),
            };
            let host = relay_hostname(url.host_str().ok_or_else(failure)?).to_owned();
            let port = url.port().unwrap_or(if secure { 465 } else { 25 });
            if port == 0 {
                return Err(failure());
            }
            Ok((
                host,
                port,
                unescape(url.username())?,
                unescape(url.password().unwrap_or(""))?,
                secure,
            ))
        })();
        if use_url {
            let (host, port, user, password, secure) = parsed?;
            config.hostname = host;
            config.port = port;
            config.username = user;
            config.password = password;
            config.secure = Some(secure);
        } else if let Ok((host, port, user, password, secure)) = parsed {
            if host.eq_ignore_ascii_case(relay_hostname(&config.hostname))
                && port == config.port
                && user == config.username
                && password == config.password
            {
                config.secure = Some(secure);
            }
        }
    }
    if config.hostname.is_empty() {
        return Err(failure());
    }
    Ok(config)
}
fn message(
    config: &MailSettings,
    to: &str,
    code: &str,
    account: Option<&str>,
    origin: &str,
    allow_login: bool,
    standalone: Option<&str>,
) -> Result<Message, Error> {
    if !valid_email(to) {
        return Err((StatusCode::BAD_REQUEST, "Invalid e-mail address.".into()));
    }
    let mut link = reqwest::Url::parse(origin).map_err(|_| failure())?;
    let hostname = link.host_str().ok_or_else(failure)?.to_owned();
    link.set_path(if account.is_some() {
        "/account"
    } else {
        "/login"
    });
    link.set_query(None);
    if let Some(id) = standalone {
        link.query_pairs_mut().append_pair("standalone", id);
    }
    let mut params = vec![("email", to), ("code", code)];
    if let Some(account) = account {
        params.extend([
            ("account", account),
            ("allowLogin", if allow_login { "true" } else { "false" }),
        ]);
    }
    let fragment = reqwest::Url::parse_with_params("https://unused.invalid/", params)
        .map_err(|_| failure())?;
    let action = if account.is_some() {
        "Verify email"
    } else {
        "Sign in"
    };
    link.set_fragment(fragment.query());
    let body = format!(
        "To confirm this email address on {hostname}, open the link and choose {action}:\n\n\
         {link}\n\n\
         Alternatively, enter this one-time verification code in the window \
         where you requested it:\n\n{code}\n"
    );
    build_message(
        config,
        to,
        &format!("Confirm this email address on {hostname}"),
        body,
    )
}

pub(crate) fn build_message(
    config: &MailSettings,
    to: &str,
    subject: &str,
    body: String,
) -> Result<Message, Error> {
    if !valid_email(&config.return_address) {
        return Err(failure());
    }
    Message::builder()
        .from(Mailbox::new(
            Some(config.server_title.clone()),
            config.return_address.parse().map_err(|_| failure())?,
        ))
        .to(Mailbox::new(None, to.parse().map_err(|_| failure())?))
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|_| failure())
}
fn relay_ca(pem: &str) -> Result<Vec<Certificate>, Error> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use x509_parser::parse_x509_certificate;
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    if pem.len() > 64 * 1024 {
        return Err(failure());
    }
    let mut certificates = Vec::new();
    let mut rest = pem.trim();
    while !rest.is_empty() {
        let block = rest.strip_prefix(BEGIN).ok_or_else(failure)?;
        let (data, tail) = block.split_once(END).ok_or_else(failure)?;
        let encoded: String = data.split_ascii_whitespace().collect();
        let der = STANDARD.decode(encoded).map_err(|_| failure())?;
        let (trailing, _) = parse_x509_certificate(&der).map_err(|_| failure())?;
        if !trailing.is_empty() {
            return Err(failure());
        }
        rustls::RootCertStore::empty()
            .add(der.as_slice().into())
            .map_err(|_| failure())?;
        certificates.push(Certificate::from_der(der).map_err(|_| failure())?);
        rest = tail.trim_start();
    }
    Ok(certificates)
}

pub(crate) fn valid_relay_ca(pem: &str) -> bool {
    relay_ca(pem).is_ok()
}

fn transport(
    config: &MailSettings,
    partial_recipients: bool,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, Error> {
    let hostname = relay_hostname(&config.hostname);
    let mut tls = TlsParameters::builder(hostname.to_owned());
    for certificate in relay_ca(&config.ca_pem)? {
        tls = tls.add_root_certificate(certificate);
    }
    let tls = tls.build().map_err(|_| failure())?;
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(hostname)
        .allow_partial_recipients(partial_recipients)
        .port(config.port)
        .timeout(Some(Duration::from_secs(600)))
        .tls(if config.secure.unwrap_or(config.port == 465) {
            Tls::Wrapper(tls)
        } else if !config.username.is_empty()
            || !config.password.is_empty()
            || !config.ca_pem.is_empty()
        {
            Tls::Required(tls)
        } else {
            Tls::Opportunistic(tls)
        });
    if !config.username.is_empty() || !config.password.is_empty() {
        builder = builder.credentials(Credentials::new(
            config.username.clone(),
            config.password.clone(),
        ));
    }
    Ok(builder.build())
}
pub(crate) async fn deliver(config: &MailSettings, message: Message) -> Result<(), Error> {
    transport(config, false)?
        .send(message)
        .await
        .map_err(|_| failure())?;
    Ok(())
}
pub(crate) type GrainTransport = AsyncSmtpTransport<Tokio1Executor>;

pub(crate) fn prepare_grain_transport(settings: MailSettings) -> Result<GrainTransport, Error> {
    static GRAIN_POOL: std::sync::Mutex<Option<(MailSettings, GrainTransport)>> =
        std::sync::Mutex::new(None);
    let mut cached = GRAIN_POOL.lock().map_err(|_| failure())?;
    let config = configuration(settings, std::env::var("MAIL_URL").ok().as_deref());
    if let Ok(config) = &config {
        if let Some((_, pool)) = cached.as_ref().filter(|(key, _)| key == config) {
            return Ok(pool.clone());
        }
    }
    // Drop the retired pool even if the replacement configuration is unusable.
    *cached = None;
    let config = config?;
    let pool = transport(&config, true)?;
    *cached = Some((config, pool.clone()));
    Ok(pool)
}

pub(crate) async fn send_grain(
    pool: &GrainTransport,
    envelope: &lettre::address::Envelope,
    raw: &[u8],
) -> Result<(), Error> {
    pool.send_raw(envelope, raw).await.map_err(|err| {
        if err.is_transient() || err.is_permanent() || err.is_client() || err.is_tls() {
            failure()
        } else {
            (
                StatusCode::BAD_GATEWAY,
                "Email delivery could not be confirmed. The relay may have accepted the message."
                    .into(),
            )
        }
    })?;
    Ok(())
}

pub(crate) async fn send_invitation(
    session: &Session,
    email: &str,
    subject: &str,
    template: &str,
) -> Result<(), Error> {
    if email.parse::<lettre::Address>().is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a valid recipient email address.".into(),
        ));
    }
    if subject.trim().is_empty()
        || subject.chars().any(char::is_control)
        || !template.contains("$KEY")
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a subject and include $KEY in the invitation message.".into(),
        ));
    }
    let repo = session.repository.as_ref().ok_or_else(failure)?;
    let (key, settings) = repo.prepare_email_invitation(&session.token, email).await?;
    let config = configuration(settings, std::env::var("MAIL_URL").ok().as_deref())?;
    let body = template.replace("$KEY", &format!("{}/signup/{key}", session.origin));
    let msg = build_message(&config, email, subject, body)?;
    transport(&config, false)?.send(msg).await.map_err(|_| {
        (
            StatusCode::FAILED_DEPENDENCY,
            "Could not confirm delivery. Check the mail relay before sending another invitation."
                .into(),
        )
    })?;
    repo.mark_invitation_sent(&key).await.map_err(|_| {
        (
            StatusCode::FAILED_DEPENDENCY,
            "The mail relay accepted the invitation, but its delivery status could not be saved."
                .into(),
        )
    })
}

pub async fn send_verification(
    session: &Session,
    email: &str,
    allow_login: bool,
) -> Result<crate::read_model::AccountSettings, Error> {
    if !valid_email(email) {
        return Err((StatusCode::BAD_REQUEST, "Invalid e-mail address.".into()));
    }
    let repo = session.repository.as_ref().ok_or_else(failure)?;
    let code = code()?;
    let issued = repo
        .prepare_verification_email(&session.token, email, &code, allow_login)
        .await?;
    send_issued(
        repo,
        issued,
        email,
        &code,
        &session.origin,
        allow_login,
        None,
    )
    .await?;
    session.account_settings().await
}

pub async fn send_login(
    repo: &crate::repository::Repository,
    email: &str,
    origin: &str,
    standalone: Option<&str>,
) -> Result<(), Error> {
    if !valid_email(email) {
        return Err((StatusCode::BAD_REQUEST, "Invalid e-mail address.".into()));
    }
    let code = code()?;
    let issued = repo.prepare_login_email(email, &code).await?;
    send_issued(repo, issued, email, &code, origin, false, standalone).await
}

async fn send_issued(
    repo: &crate::repository::Repository,
    issued: crate::domain::VerificationEmail,
    email: &str,
    code: &str,
    origin: &str,
    allow_login: bool,
    standalone: Option<&str>,
) -> Result<(), Error> {
    deliver_issued(repo, &issued, |config| {
        message(
            config,
            email,
            code,
            issued.account_key.as_deref(),
            origin,
            allow_login,
            standalone,
        )
    })
    .await
}

pub(crate) async fn send_powerbox_code(
    repo: &crate::repository::Repository,
    issued: crate::domain::VerificationEmail,
    email: &str,
    code: &str,
    origin: &str,
) -> Result<(), Error> {
    deliver_issued(repo,&issued,|config| {
        let url = reqwest::Url::parse(origin).map_err(|_| failure())?;
        let host = url.host_str().ok_or_else(failure)?;
        build_message(config,email,&format!("Confirm this email address on {host}"),format!("To share this email address with the app on {host}, enter this code in the connection dialog:\n\n{code}\n"))
    }).await
}
async fn deliver_issued(
    repo: &crate::repository::Repository,
    issued: &crate::domain::VerificationEmail,
    build: impl FnOnce(&MailSettings) -> Result<Message, Error>,
) -> Result<(), Error> {
    let result = async {
        let config = configuration(
            issued.settings.clone(),
            std::env::var("MAIL_URL").ok().as_deref(),
        )?;
        let message = build(&config)?;
        deliver(&config, message).await
    }
    .await;
    if let Err(error) = result {
        repo.discard_verification_email(issued).await?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod relay_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_are_single_mailboxes_and_configuration_preserves_precedence() {
        for email in ["a@test.example", "a+b@test.example", "a’b@test.example"] {
            assert!(valid_email(email));
        }
        for email in [
            "a@test,b@test",
            "a@test\r\nBcc:b@test",
            "Name <a@test>",
            "a@@test",
            "",
        ] {
            assert!(!valid_email(email));
        }
        let base = MailSettings {
            return_address: "sandstorm@test.example".into(),
            hostname: "localhost".into(),
            port: 25,
            ..Default::default()
        };
        let overridden =
            configuration(base.clone(), Some("smtps://u%40x:p%2Bq@relay.test")).unwrap();
        assert_eq!(overridden.hostname, "relay.test");
        assert_eq!(overridden.port, 465);
        assert_eq!(overridden.username, "u@x");
        assert_eq!(overridden.password, "p+q");
        let explicit = MailSettings {
            hostname: "explicit.test".into(),
            ..base
        };
        assert_eq!(
            configuration(explicit, Some("smtp://fallback.test"))
                .unwrap()
                .hostname,
            "explicit.test"
        );
    }
    #[test]
    fn mail_url_scheme_applies_to_custom_ports_and_exact_legacy_imports() {
        let url = "smtps://user:p%40ss@relay.example:2465";
        let imported = configuration(MailSettings::default(), Some(url)).unwrap();
        assert_eq!(imported.secure, Some(true));
        assert_eq!(imported.port, 2465);
        let mut stored = imported;
        stored.secure = None;
        assert_eq!(
            configuration(stored.clone(), Some(url)).unwrap().secure,
            Some(true)
        );
        for host in ["::1", "[::1]"] {
            let ipv6 = MailSettings {
                hostname: host.into(),
                ..stored.clone()
            };
            assert_eq!(
                configuration(ipv6, Some("smtps://user:p%40ss@[::1]:2465"))
                    .unwrap()
                    .secure,
                Some(true)
            );
        }
        stored.secure = Some(false);
        assert_eq!(
            configuration(stored.clone(), Some(url)).unwrap().secure,
            Some(false)
        );
        stored.secure = None;
        stored.password = "changed".into();
        assert_eq!(configuration(stored, Some(url)).unwrap().secure, None);
        assert_eq!(
            configuration(MailSettings::default(), Some("smtp://relay:465"))
                .unwrap()
                .secure,
            Some(false)
        );
        assert!(configuration(MailSettings::default(), Some("https://relay")).is_err());
    }

    #[test]
    fn extra_relay_trust_accepts_only_public_certificate_blocks() {
        let cert = rcgen::generate_simple_self_signed(vec!["relay.example".to_owned()]).unwrap();
        let pem = cert.cert.pem();
        let key = cert.signing_key.serialize_pem();
        assert!(valid_relay_ca(""));
        assert!(valid_relay_ca(&format!("{pem}\n{pem}")));
        assert!(!valid_relay_ca(&format!("{pem}\n{key}")));
        assert!(!valid_relay_ca(&format!("not a certificate\n{pem}")));
        assert!(!valid_relay_ca(&" ".repeat(65537)));
    }

    #[tokio::test]
    async fn cached_grain_transport_revalidates_changed_trust() {
        let mut settings = MailSettings {
            hostname: "pool.example".into(),
            port: 2525,
            secure: Some(false),
            ..Default::default()
        };
        assert!(prepare_grain_transport(settings.clone()).is_ok());
        settings.ca_pem = "invalid trust".into();
        assert!(prepare_grain_transport(settings).is_err());
    }

    #[test]
    fn codes_and_links_keep_secrets_out_of_url_paths() {
        let code = code().unwrap();
        assert_eq!(code.len(), 12);
        let config = MailSettings {
            return_address: "sandstorm@test.example".into(),
            ..Default::default()
        };
        let msg = message(
            &config,
            "person@test.example",
            &code,
            Some("account-id"),
            "https://shell.test:7443",
            false,
            None,
        )
        .unwrap();
        let bytes = String::from_utf8(msg.formatted()).unwrap();
        assert!(bytes.contains("/account#email="));
        assert!(!bytes.contains("/account?"));
        let login = message(
            &config,
            "person@test.example",
            &code,
            None,
            "https://shell.test:7443",
            false,
            Some("attempt"),
        )
        .unwrap();
        let formatted = login.formatted();
        let parsed = mail_parser::MessageParser::default()
            .parse(&formatted)
            .unwrap();
        assert!(parsed
            .body_text(0)
            .unwrap()
            .contains("/login?standalone=attempt#email="));
    }
}
