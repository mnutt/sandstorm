pub(crate) use crate::storage::mail::*;
use crate::{application_error::Error, session::Session};
use axum::http::StatusCode;
use lettre::AsyncTransport;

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
