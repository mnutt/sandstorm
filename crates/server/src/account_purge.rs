//! Standalone account-deletion scheduler and post-commit admin notification.
use crate::{backend::Backend, domain::MailSettings, repository::Repository};
use futures::{stream, StreamExt};
use lettre::{message::header::ContentType, Message};
use std::{sync::Arc, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GrainProgress {
    Queued,
    Waiting,
    Ready,
    Gone,
}

pub(crate) async fn purge(
    repo: &Repository,
    backend: &Backend,
    id: &str,
) -> Result<bool, crate::cleanup::Error> {
    for _ in 0..16 {
        match repo.purge_next_grain(id).await? {
            GrainProgress::Queued => continue,
            GrainProgress::Waiting => return Ok(false),
            GrainProgress::Gone => return Ok(true),
            GrainProgress::Ready => {
                let Ok(result) =
                    tokio::time::timeout(Duration::from_secs(60), backend.delete_user(id)).await
                else {
                    return Ok(false);
                };
                result?;
                repo.finish_account_purge(id).await?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) async fn run(repo: Arc<Repository>, backend: Backend) {
    let day = Duration::from_secs(24 * 60 * 60);
    let retry = Duration::from_secs(60);
    loop {
        let mut delay = day;
        let mut after = String::new();
        loop {
            let ids = match repo.claim_due_accounts(&after).await {
                Ok(ids) => ids,
                Err(error) => {
                    eprintln!("Could not scan scheduled account deletions: {error}");
                    delay = retry;
                    break;
                }
            };
            let Some(last) = ids.last() else { break };
            after.clone_from(last);
            let mut work = stream::iter(ids.iter())
                .map(|id| purge(&repo, &backend, id))
                .buffer_unordered(4);
            while let Some(result) = work.next().await {
                match result {
                    Ok(true) => (),
                    Ok(false) => delay = retry,
                    Err(error) => {
                        eprintln!("Could not finish scheduled account deletion: {error:?}");
                        delay = retry;
                    }
                }
            }
        }
        tokio::time::sleep(delay).await;
    }
}

pub(crate) struct DeletionMail {
    pub target_email: Option<String>,
    pub admin_name: Option<String>,
    pub recipients: Vec<(String, String)>,
}

impl DeletionMail {
    fn message(
        &self,
        settings: &MailSettings,
        to: &str,
        origin: &str,
        target: &str,
        feedback: &str,
    ) -> Option<Message> {
        let mut link = reqwest::Url::parse(origin).ok()?;
        link.set_path("/admin/users");
        link.path_segments_mut().ok()?.push(target);
        link.set_query(None);
        link.set_fragment(None);
        let title = &settings.server_title;
        let user = self
            .target_email
            .clone()
            .unwrap_or_else(|| format!("userId={target}"));
        let subject = format!("Account for {user} on {title} will be deleted in 7 days");
        let mut body = match &self.admin_name {
            Some(admin) => format!("{admin} has requested that the Sandstorm account held by {user} on {title} be deleted."),
            None => format!("{user} has requested that their account be deleted on {title}."),
        };
        body.push_str(&format!(" The account has been suspended and will be fully deleted in seven days. To cancel the deletion, go to: {link}"));
        if !feedback.is_empty() {
            body.push_str("\nUser gave the following feedback: ");
            body.push_str(feedback);
        }
        deletion_message(settings, to, subject, body)
    }
}

fn deletion_message(
    settings: &MailSettings,
    to: &str,
    subject: String,
    body: String,
) -> Option<Message> {
    if subject.chars().any(char::is_control) {
        return None;
    }
    Message::builder()
        .from(lettre::message::Mailbox::new(
            None,
            settings.return_address.parse().ok()?,
        ))
        .to(lettre::message::Mailbox::new(None, to.parse().ok()?))
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body)
        .ok()
}

// A committed suspension remains successful even when an address or relay fails.
pub(crate) async fn notify_deletion(
    repo: &Repository,
    target: &str,
    admin: Option<&str>,
    feedback: &str,
    origin: &str,
) {
    let (settings, notice) = match repo.deletion_mail(target, admin).await {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("Could not prepare account deletion notices: {error}");
            return;
        }
    };
    let Ok(relay) = crate::mail::prepare_grain_transport(settings.clone()) else {
        eprintln!("Could not prepare the mail relay for account deletion notices");
        return;
    };
    if admin.is_none() {
        if let Some(to) = &notice.target_email {
            let title = &settings.server_title;
            let subject = format!("Your account on {title} will be deleted in 7 days.");
            let body = format!("You requested deletion of your Sandstorm account on {title}. Your account is suspended and will be fully deleted in seven days. Sign in again at {origin} within seven days to cancel deletion.\n\nIf you did not request this, contact the server administrator immediately.");
            if let Some(message) = deletion_message(&settings, to, subject, body) {
                if crate::mail::send_grain(&relay, message.envelope(), &message.formatted())
                    .await
                    .is_err()
                {
                    eprintln!("Could not deliver account deletion confirmation");
                }
            }
        }
    }
    for (id, to) in &notice.recipients {
        if !matches!(repo.current_deletion_recipient(id).await, Ok(Some(current)) if &current == to)
        {
            continue;
        }
        let Some(message) = notice.message(&settings, to, origin, target, feedback) else {
            eprintln!("Could not construct admin account deletion notice");
            continue;
        };
        if crate::mail::send_grain(&relay, message.envelope(), &message.formatted())
            .await
            .is_err()
        {
            eprintln!("Could not deliver admin account deletion notice");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admin_notice_matches_legacy_subject_sender_recipient_and_cancel_link() {
        let notice = DeletionMail {
            admin_name: Some("Alice".into()),
            target_email: None,
            recipients: vec![
                ("alice".into(), "alice@example.org".into()),
                ("bob".into(), "bob@example.org".into()),
            ],
        };
        let settings = MailSettings {
            server_title: "Cloud".into(),
            return_address: "cloud@example.org".into(),
            hostname: String::new(),
            port: 25,
            username: String::new(),
            ..Default::default()
        };
        for (_, to) in &notice.recipients {
            let message = notice
                .message(&settings, to, "https://example.org/", "123", "")
                .unwrap();
            assert_eq!(message.envelope().to().len(), 1);
            assert_eq!(message.envelope().to()[0].to_string(), *to);
            assert_eq!(
                message.envelope().from().unwrap().to_string(),
                "cloud@example.org"
            );
            let raw = String::from_utf8(message.formatted()).unwrap();
            assert!(
                raw.contains("Subject: Account for userId=123 on Cloud will be deleted in 7 days")
            );
            // Decode MIME transfer encoding before checking the actual body.
            let parsed = mail_parser::MessageParser::default()
                .parse(raw.as_bytes())
                .unwrap();
            let body = parsed.body_text(0).unwrap();
            assert!(body.contains("Alice has requested that the Sandstorm account held by userId=123 on Cloud be deleted."));
            assert!(body.contains("fully deleted in seven days."));
            assert!(body.contains("https://example.org/admin/users/123"));
        }
    }
}
