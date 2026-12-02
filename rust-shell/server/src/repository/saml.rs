//! Verified SAML identities, credential publication and service-provider logout.
use super::{error::storage_error, hash, Error, Repository};
use mongodb::bson::{doc, DateTime};
use quick_xml::escape::escape;

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SamlIdentity {
    pub(super) session: SamlSession,
    pub(super) email: String,
    pub(super) display_name: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SamlSession {
    pub(super) provider: String,
    pub(super) issuer: String,
    pub(super) qualifier: Option<String>,
    pub(super) sp_qualifier: Option<String>,
    pub(super) sp_provided_id: Option<String>,
    pub(super) deadline: Option<DateTime>,
    pub(super) subject: String,
    pub(super) session_indexes: Vec<String>,
    pub(super) name_id: String,
    pub(super) name_id_format: Option<String>,
}

impl Repository {
    pub(super) async fn saml_credential(
        &self,
        tx: &mut mongodb::ClientSession,
        proof: &super::saml_flow::ConfirmedSaml,
    ) -> Result<mongodb::bson::Document, Error> {
        self.consume_saml(tx, proof).await?;
        let identity = &proof.identity;
        if identity.session.name_id.is_empty() || identity.email.is_empty() {
            return Err(Error::Invalid(
                "SAML sign-in requires a subject and email address.",
            ));
        }
        if identity
            .session
            .deadline
            .is_some_and(|deadline| deadline <= DateTime::now())
        {
            return Err(Error::Invalid("The identity provider session has expired."));
        }
        let applies = doc! {
            "samlSubject":&identity.session.subject,"appliesUntil":{"$gt":DateTime::now()},
            "$or":[{"indexes":{"$size":0}},{"indexes":{"$in":&identity.session.session_indexes}}],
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
        // XML NameIDs cannot contain NUL. This namespace cannot collide with an
        // existing Meteor credential or be claimed by a raw Meteor NameID.
        let scoped_id = format!("scoped\0{}", identity.session.subject);
        let mut service =
            doc! {"id":&scoped_id,"nameID":&identity.session.name_id,"email":&identity.email};
        if let Some(value) = &identity.display_name {
            service.insert("displayName", value);
        }
        if let Some(value) = &identity.session.name_id_format {
            service.insert("nameIDFormat", value);
        }
        self.publish_provider_credential(
            tx,
            "saml",
            service,
            (name, &handle, "neutral"),
            &scoped_id,
        )
        .await
    }
    pub async fn saml_logout_destination(&self, token: &str) -> Result<Option<String>, Error> {
        self.authorize(token).await?;
        let session = self
            .find("rustShellLinkedSessions", doc! {"_id":hash(token)})
            .await?
            .ok_or(Error::Unauthorized)?;
        let Ok(identity) = session.get_document("saml") else {
            return Ok(None);
        };
        let identity: SamlSession = mongodb::bson::deserialize_from_document(identity.clone())
            .map_err(|_| Error::Unavailable)?;
        let config = self.saml_config().await?;
        if config.fingerprint() != identity.provider {
            return Err(Error::Invalid("SAML configuration changed since sign-in."));
        }
        if config.logout_endpoint.is_empty() {
            return Ok(None);
        }
        let signer = self.saml_signer().await?;
        let endpoint = super::saml_slo::endpoint(&config.logout_endpoint)?;
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let id = format!("_{:032x}", u128::from_be_bytes(nonce));
        let now = DateTime::now();
        let instant = now
            .try_to_rfc3339_string()
            .map_err(|_| Error::Unavailable)?;
        let mut attrs = String::new();
        for (key, value) in [
            ("Format", identity.name_id_format),
            ("NameQualifier", identity.qualifier),
            ("SPNameQualifier", identity.sp_qualifier),
            ("SPProvidedID", identity.sp_provided_id),
        ] {
            if let Some(value) = value {
                attrs.push_str(&format!(" {key}=\"{}\"", escape(&value)));
            }
        }
        let indexes: String = identity
            .session_indexes
            .iter()
            .map(|index| format!("<samlp:SessionIndex>{}</samlp:SessionIndex>", escape(index)))
            .collect();
        let xml = format!(
            r#"<samlp:LogoutRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="{id}" Version="2.0" IssueInstant="{instant}" Destination="{}"><saml:Issuer>{}</saml:Issuer><saml:NameID{attrs}>{}</saml:NameID>{indexes}</samlp:LogoutRequest>"#,
            escape(endpoint.as_str()),
            escape(&config.issuer),
            escape(&identity.name_id)
        );
        let url = signer.redirect(endpoint, "SAMLRequest", xml, None).await?;
        self.db.collection::<mongodb::bson::Document>("rustShellSamlAttempts").insert_one(doc!{
            "_id":format!("sp-logout:{id}"), "issuer":identity.issuer,"config":identity.provider,
            "expires":DateTime::from_millis(now.timestamp_millis()+300_000)
        }).await.map_err(storage_error("slo.start"))?;
        Ok(Some(url))
    }
}
