//! Google credential projection preserves refresh tokens when a later grant omits one.
use super::{
    email_credentials::{email_handle, filter_handle},
    Error, Repository,
};
use crate::{google::Verified, oauth::Provider};
use mongodb::{
    bson::{doc, serialize_to_document, Document},
    ClientSession,
};
impl Repository {
    pub(super) async fn google_credential(
        &self,
        tx: &mut ClientSession,
        verified: &Verified,
    ) -> Result<Document, Error> {
        let identity = &verified.identity;
        if identity.id.is_empty() || identity.email.is_empty() {
            return Err(Error::Unauthorized);
        }
        let mut service = serialize_to_document(identity).map_err(|_| Error::Unavailable)?;
        service.extend(doc! {"accessToken":&verified.access_token,"expiresAt":verified.expires_at,"scope":&verified.scopes});
        if let Some(token) = &verified.refresh_token {
            if !token.is_empty() {
                service.insert("refreshToken", token);
            }
        }
        if let Some(token) = &verified.id_token {
            service.insert("idToken", token);
        }
        let name = identity
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("Name Unknown");
        let mut handle = email_handle(&identity.email);
        if handle.is_empty() {
            handle = filter_handle(name);
        }
        let pronoun = match identity.gender.as_deref() {
            Some("male") => "male",
            Some("female") => "female",
            Some("robot") => "robot",
            _ => "neutral",
        };
        self.publish_provider_credential(
            tx,
            Provider::Google.name(),
            service,
            (name, &handle, pronoun),
            &identity.id,
        )
        .await
    }
}
