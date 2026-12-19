//! OIDC identities are keyed by the verified issuer and subject in both shells.
use super::{
    email_credentials::{email_handle, filter_handle},
    error::storage_error,
    presentation::at,
    Error, Repository,
};
use crate::{oauth::Provider, oidc::Verified};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};
// Keep the byte framing identical to shell/imports/oidc/identity.mjs.
pub(super) fn oidc_service_id(issuer: &str, subject: &str) -> String {
    format!(
        "oidc-v1:{}",
        super::hash(&format!("{}:{issuer}{subject}", issuer.len()))
    )
}

impl Repository {
    pub(super) async fn oidc_credential(
        &self,
        tx: &mut ClientSession,
        verified: &Verified,
    ) -> Result<Document, Error> {
        if verified.issuer.is_empty() || verified.subject.is_empty() {
            return Err(Error::Unauthorized);
        }
        let users = self.db.collection::<Document>("users");
        let binding = doc! {"type":"credential","services.oidc.issuer":&verified.issuer,
        "services.oidc.subject":&verified.subject};
        let id = if let Some(existing) = users
            .find_one(binding)
            .session(&mut *tx)
            .await
            .map_err(storage_error("oidc.subject"))?
        {
            at(&existing, "services.oidc.id")
                .cloned()
                .ok_or(Error::Unauthorized)?
        } else {
            let id = oidc_service_id(&verified.issuer, &verified.subject);
            // An arbitrary alias from an older writer might occupy even a derived ID.
            if users
                .find_one(doc! {"services.oidc.id":&id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("oidc.identity"))?
                .is_some()
            {
                return Err(Error::Invalid(
                    "This OIDC service ID belongs to another credential.",
                ));
            }
            Bson::String(id)
        };
        let key = match &id {
            Bson::String(value) if !value.is_empty() => value.clone(),
            Bson::Int32(value) => value.to_string(),
            Bson::Int64(value) => value.to_string(),
            Bson::Double(value) if value.fract() == 0.0 && value.abs() <= 9007199254740991.0 => {
                (*value as i64).to_string()
            }
            _ => return Err(Error::Unauthorized),
        };
        let mut service = doc! {"id":id,"issuer":&verified.issuer,"subject":&verified.subject,"username":&verified.username,
        "name":&verified.name,"email":&verified.email,"email_verified":verified.email_verified,"accessToken":&verified.access_token};
        if let Some(token) = &verified.refresh_token {
            if !token.is_empty() {
                service.insert("refreshToken", token);
            }
        }
        if let Some(expires) = verified.expires_at {
            service.insert("expiresAt", expires);
        }
        let name = verified
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("Name Unknown");
        let mut handle = email_handle(verified.email.as_deref().unwrap_or(""));
        if handle.is_empty() {
            handle = filter_handle(name);
        }
        self.publish_provider_credential(
            tx,
            Provider::Oidc.name(),
            service,
            (name, &handle, "neutral"),
            &key,
        )
        .await
    }
}
