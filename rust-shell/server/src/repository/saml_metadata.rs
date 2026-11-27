//! Public service-provider metadata for the shared Sandstorm entity.
use super::{error::storage_error, saml_slo, Error, Repository};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::bson::{doc, Document};
use quick_xml::escape::escape;
use rustls::pki_types::{pem::PemObject, CertificateDer};

impl Repository {
    pub(super) fn saml_entity_id<'a>(
        &'a self,
        configured: Option<&'a str>,
    ) -> Result<&'a str, Error> {
        configured
            .filter(|s| !s.is_empty())
            .or(self.main_url.host_str())
            .ok_or(Error::Unavailable)
    }

    pub async fn saml_metadata(&self, origin: &str) -> Result<String, Error> {
        // Metadata is needed during registration, before the IdP is configured.
        let (entity, logout) = tokio::try_join!(
            self.find("settings", doc! {"_id":"samlEntityId"}),
            self.find("settings", doc! {"_id":"samlLogout"}),
        )?;
        let entity = self.saml_entity_id(entity.as_ref().and_then(|d| d.get_str("value").ok()))?;
        let certificate = if logout
            .as_ref()
            .and_then(|d| d.get_str("value").ok())
            .is_some_and(|v| saml_slo::endpoint(v).is_ok())
        {
            let row = self
                .db
                .collection::<Document>("rustShellSamlKeys")
                .find_one(doc! {"_id":"signing","privateKey":{"$type":"string","$ne":""}})
                .projection(doc! {"certificate":1,"_id":0})
                .await
                .map_err(storage_error("saml.metadata_certificate"))?;
            row.as_ref()
                .map(|d| {
                    let invalid =
                        || Error::Invalid("Invalid SAML service-provider signing certificate.");
                    let pem = d.get_str("certificate").map_err(|_| invalid())?;
                    let der =
                        CertificateDer::from_pem_slice(pem.as_bytes()).map_err(|_| invalid())?;
                    let cert = STANDARD.encode(der.as_ref());
                    saml_rs::crypto::keys::load_certificate(&cert).map_err(|_| invalid())?;
                    Ok::<_, Error>(cert)
                })
                .transpose()?
        } else {
            None
        };
        let main = self.main_url.as_str().trim_end_matches('/');
        Ok(descriptor(entity, main, origin, certificate.as_deref()))
    }
}

fn descriptor(entity: &str, main: &str, rust: &str, cert: Option<&str>) -> String {
    let main = escape(main);
    let rust = escape(rust);
    let redirect = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
    let post = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";
    let key = cert.map(|c| format!(r#"<KeyDescriptor use="signing"><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{c}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></KeyDescriptor>"#)).unwrap_or_default();
    let logout = cert.map(|_| format!(r#"<SingleLogoutService Binding="{redirect}" Location="{rust}/auth/saml/logout" ResponseLocation="{rust}/auth/saml/logout/response"/>"#)).unwrap_or_default();
    format!(
        r#"<EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" xmlns:ds="http://www.w3.org/2000/09/xmldsig#" entityID="{}">
<SPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
{key}<SingleLogoutService Binding="{redirect}" Location="{main}/saml/logout/default"/>{logout}
<NameIDFormat>urn:oasis:names:tc:SAML:2.0:nameid-format:persistent</NameIDFormat>
<AssertionConsumerService Binding="{post}" Location="{main}/_saml/validate/default" index="1" isDefault="true"/>
<AssertionConsumerService Binding="{post}" Location="{rust}/auth/saml/callback" index="2"/>
</SPSSODescriptor></EntityDescriptor>"#,
        escape(entity)
    )
}
