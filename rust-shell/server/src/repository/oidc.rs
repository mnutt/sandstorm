//! OIDC account keys retain the provider's existing mapping, with issuer/subject binding.
use super::{
    email_credentials::{email_handle, filter_handle},
    error::storage_error,
    presentation::string,
    Error, Repository,
};
use crate::{oauth::Provider, oidc::Verified};
use mongodb::{
    bson::{doc, serialize_to_bson, Document},
    ClientSession,
};
impl Repository {
    pub(super) async fn oidc_credential(
        &self,
        tx: &mut ClientSession,
        verified: &Verified,
    ) -> Result<Document, Error> {
        let mut id = serialize_to_bson(&verified.id).map_err(|_| Error::Unavailable)?;
        // Once bound, the standard issuer/subject pair wins over mutable provider
        // aliases. Publication locks the provider setting in this transaction.
        if let Some(existing) = self.db.collection::<Document>("users")
            .find_one(doc! {"type":"credential","services.oidc.issuer":&verified.issuer,"services.oidc.subject":&verified.subject})
            .session(&mut *tx).await.map_err(storage_error("oidc.subject"))? {
            id = super::presentation::at(&existing,"services.oidc.id").cloned().ok_or(Error::Unauthorized)?;
        }
        let key = match &id {
            mongodb::bson::Bson::String(id) => id.clone(),
            mongodb::bson::Bson::Int64(id) => id.to_string(),
            mongodb::bson::Bson::Int32(id) => id.to_string(),
            _ => return Err(Error::Unauthorized),
        };
        if verified.id.to_string().is_empty()
            || verified.subject.is_empty()
            || verified.issuer.is_empty()
        {
            return Err(Error::Unauthorized);
        }
        if let Some(existing) = self
            .db
            .collection::<Document>("users")
            .find_one(doc! {"services.oidc.id":&id,"type":"credential"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("oidc.identity"))?
        {
            for (field, expected) in [
                ("services.oidc.issuer", &verified.issuer),
                ("services.oidc.subject", &verified.subject),
            ] {
                let previous = string(&existing, field);
                if !previous.is_empty() && previous != *expected {
                    return Err(Error::Invalid(
                        "This provider identity does not match the existing account.",
                    ));
                }
            }
        }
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
