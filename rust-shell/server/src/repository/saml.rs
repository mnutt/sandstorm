//! Service-provider initiated SAML logout using the HTTP Redirect binding.
use super::{account_settings::credential_ids, presentation::string, Error, Repository};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::bson::{doc, DateTime};
use quick_xml::escape::escape;
use reqwest::Url;

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SamlIdentity {
    pub(super) logout_subject: String,
    pub(super) session_indexes: Vec<String>,
    pub(super) id: String,
    pub(super) email: String,
    pub(super) display_name: Option<String>,
    #[serde(rename = "nameIDFormat")]
    pub(super) name_id_format: Option<String>,
}

impl Repository {
    pub(super) async fn saml_credential(
        &self,
        tx: &mut mongodb::ClientSession,
        identity: &SamlIdentity,
    ) -> Result<mongodb::bson::Document, Error> {
        if identity.id.is_empty() || identity.email.is_empty() {
            return Err(Error::Invalid(
                "SAML sign-in requires a subject and email address.",
            ));
        }
        let applies = doc! {
            "samlSubject":&identity.logout_subject,"appliesUntil":{"$gt":DateTime::now()},
            "$or":[{"indexes":{"$size":0}},{"indexes":{"$in":&identity.session_indexes}}],
        };
        if self
            .db
            .collection::<mongodb::bson::Document>("rustShellSamlAttempts")
            .find_one(applies)
            .session(&mut *tx)
            .await
            .map_err(super::error::storage_error("slo.check"))?
            .is_some()
        {
            return Err(Error::Invalid(
                "The identity provider has signed this session out.",
            ));
        }
        let handle = super::email_credentials::email_handle(&identity.email);
        let name = identity
            .display_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&handle);
        let mut service = doc! {"id":&identity.id,"email":&identity.email};
        if let Some(value) = &identity.display_name {
            service.insert("displayName", value);
        }
        if let Some(value) = &identity.name_id_format {
            service.insert("nameIDFormat", value);
        }
        self.publish_provider_credential(
            tx,
            "saml",
            service,
            (name, &handle, "neutral"),
            &identity.id,
        )
        .await
    }
    pub async fn saml_logout_destination(&self, token: &str) -> Result<Option<String>, Error> {
        let account = self.authorize(token).await?;
        let ids = credential_ids(&account.user, "loginCredentials");
        let Some(credential) = self
            .find(
                "users",
                doc! {"_id":{"$in":ids},"services.saml":{"$exists":true}},
            )
            .await?
        else {
            return Ok(None);
        };
        let setting = |id| async move {
            Ok::<_, Error>(
                self.find("settings", doc! {"_id":id})
                    .await?
                    .map(|s| string(&s, "value"))
                    .unwrap_or_default(),
            )
        };
        let (destination, issuer) =
            tokio::try_join!(setting("samlLogout"), setting("samlEntityId"))?;
        let issuer = if issuer.is_empty() {
            self.main_url.host_str().ok_or(Error::Unavailable)?
        } else {
            &issuer
        };
        logout_url(
            &destination,
            issuer,
            &string(&credential, "services.saml.id"),
            &string(&credential, "services.saml.nameIDFormat"),
        )
        .map(Some)
    }
}

fn logout_url(endpoint: &str, issuer: &str, name: &str, format: &str) -> Result<String, Error> {
    let invalid = Error::Invalid("Invalid SAML logout configuration.");
    let mut url = Url::parse(endpoint).map_err(|_| invalid.clone())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || name.is_empty()
        || url.query_pairs().any(|(key, _)| key == "SAMLRequest")
    {
        return Err(invalid);
    }
    let format = if format.is_empty() {
        "urn:oasis:names:tc:SAML:2.0:nameid-format:persistent"
    } else {
        format
    };
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
    let instant = DateTime::now()
        .try_to_rfc3339_string()
        .map_err(|_| Error::Unavailable)?;
    let xml = format!(
        r#"<samlp:LogoutRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_{:032x}" Version="2.0" IssueInstant="{}" Destination="{}"><saml:Issuer>{}</saml:Issuer><saml:NameID Format="{}">{}</saml:NameID></samlp:LogoutRequest>"#,
        u128::from_be_bytes(nonce),
        instant,
        escape(endpoint),
        escape(issuer),
        escape(format),
        escape(name)
    );
    let request = miniz_oxide::deflate::compress_to_vec(xml.as_bytes(), 6);
    url.query_pairs_mut()
        .append_pair("SAMLRequest", &STANDARD.encode(request));
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logout_rejects_unsafe_or_ambiguous_destinations() {
        for endpoint in [
            "http://idp.example/logout",
            "https://user@idp.example/logout",
            "https://idp.example/logout#fragment",
            "https://idp.example/logout?SAMLRequest=old",
        ] {
            assert!(logout_url(endpoint, "shell", "alice", "").is_err());
        }
    }
}
