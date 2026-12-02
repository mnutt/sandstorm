//! SMTP transport and orchestration. No automatic retry after an uncertain send.
use crate::{application_error::Error, domain::MailSettings, session::Session};
use axum::http::StatusCode;
use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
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
pub(crate) fn configuration(
    mut config: MailSettings,
    mail_url: Option<&str>,
) -> Result<MailSettings, Error> {
    let legacy_default = config.hostname == "localhost"
        && config.port == 25
        && config.username.is_empty()
        && config.password.is_empty();
    if config.hostname.is_empty() || legacy_default {
        if let Some(url) = mail_url
            .and_then(|value| reqwest::Url::parse(value).ok())
            .filter(|url| url.host_str().is_some())
        {
            config.hostname = url.host_str().unwrap().into();
            config.port = url
                .port()
                .unwrap_or(if url.scheme() == "smtps" { 465 } else { 25 });
            config.username = unescape(url.username())?;
            config.password = unescape(url.password().unwrap_or(""))?;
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
fn transport(
    config: &MailSettings,
    partial_recipients: bool,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, Error> {
    // Match the existing server SMTP policy: implicit TLS on 465, opportunistic
    // STARTTLS otherwise, including its existing self-signed certificate support.
    let tls = TlsParameters::builder(config.hostname.clone())
        .dangerous_accept_invalid_certs(true)
        .dangerous_accept_invalid_hostnames(true)
        .build()
        .map_err(|_| failure())?;
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&config.hostname)
        .allow_partial_recipients(partial_recipients)
        .port(config.port)
        .timeout(Some(Duration::from_secs(600)))
        .tls(if config.port == 465 {
            Tls::Wrapper(tls)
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
pub(crate) async fn deliver_grain(
    settings: MailSettings,
    envelope: &lettre::address::Envelope,
    raw: &[u8],
) -> Result<(), Error> {
    type Pool = AsyncSmtpTransport<Tokio1Executor>;
    static GRAIN_POOL: std::sync::Mutex<Option<(MailSettings, Pool)>> = std::sync::Mutex::new(None);
    let config = configuration(settings, std::env::var("MAIL_URL").ok().as_deref())?;
    let pool = {
        let mut cached = GRAIN_POOL.lock().map_err(|_| failure())?;
        if let Some((_, pool)) = cached.as_ref().filter(|(key, _)| key == &config) {
            pool.clone()
        } else {
            let pool = transport(&config, true)?;
            *cached = Some((config, pool.clone()));
            pool
        }
    };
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
