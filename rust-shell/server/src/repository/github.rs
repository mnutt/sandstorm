//! GitHub credential projection into the shared OAuth transaction.
use super::{Error, Repository};
use crate::{github::Verified, oauth::Provider};
use mongodb::{
    bson::{doc, serialize_to_bson, Document},
    ClientSession,
};
impl Repository {
    pub(super) async fn github_credential(
        &self,
        tx: &mut ClientSession,
        verified: &Verified,
    ) -> Result<Document, Error> {
        let identity = &verified.identity;
        if identity.id <= 0 || identity.login.is_empty() {
            return Err(Error::Unauthorized);
        }
        let email = identity
            .email
            .as_deref()
            .filter(|e| !e.is_empty())
            .or_else(|| {
                verified
                    .emails
                    .iter()
                    .find(|e| e.primary)
                    .map(|e| e.email.as_str())
            })
            .unwrap_or("");
        let service = doc! {"id":identity.id,"username":&identity.login,"name":&identity.name,"email":email,
        "avatar":&identity.avatar_url,"company":&identity.company,"blog":&identity.blog,"location":&identity.location,"bio":&identity.bio,
        "emails":serialize_to_bson(&verified.emails).map_err(|_|Error::Unavailable)?,"accessToken":&verified.access_token};
        let handle = super::email_credentials::filter_handle(&identity.login);
        self.publish_provider_credential(
            tx,
            Provider::Github.name(),
            service,
            (
                identity
                    .name
                    .as_deref()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&identity.login),
                &handle,
                "neutral",
            ),
            &identity.id.to_string(),
        )
        .await
    }
}
