//! Public service-provider metadata for the shared Sandstorm entity.
use super::{saml_slo, Error, Repository};
use mongodb::bson::doc;
use quick_xml::escape::escape;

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
            match self.configured_saml_signer().await {
                Ok(signer) => signer.map(|s| s.certificate.clone()),
                Err(Error::Invalid(_)) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let main = self.main_url.as_str().trim_end_matches('/');
        Ok(descriptor(
            entity,
            (origin != self.primary_origin()).then_some(main),
            origin,
            certificate.as_deref(),
        ))
    }
}

fn descriptor(entity: &str, main: Option<&str>, rust: &str, cert: Option<&str>) -> String {
    let rust = escape(rust);
    let redirect = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
    let post = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";
    let key = cert.map(|c| format!(r#"<KeyDescriptor use="signing"><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{c}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></KeyDescriptor>"#)).unwrap_or_default();
    let logout = cert.map(|_| format!(r#"<SingleLogoutService Binding="{redirect}" Location="{rust}/auth/saml/logout" ResponseLocation="{rust}/auth/saml/logout/response"/>"#)).unwrap_or_default();
    let legacy_logout = main
        .map(|url| {
            format!(
                r#"<SingleLogoutService Binding="{redirect}" Location="{}/saml/logout/default"/>"#,
                escape(url)
            )
        })
        .unwrap_or_default();
    let legacy_consumer = main.map(|url| format!(r#"<AssertionConsumerService Binding="{post}" Location="{}/_saml/validate/default" index="1" isDefault="true"/>"#, escape(url))).unwrap_or_default();
    let native_default = if main.is_none() {
        r#" isDefault="true""#
    } else {
        ""
    };
    format!(
        r#"<EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" xmlns:ds="http://www.w3.org/2000/09/xmldsig#" entityID="{}">
<SPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
{key}{legacy_logout}{logout}
<NameIDFormat>urn:oasis:names:tc:SAML:2.0:nameid-format:persistent</NameIDFormat>
{legacy_consumer}
<AssertionConsumerService Binding="{post}" Location="{rust}/auth/saml/callback" index="2"{native_default}/>
</SPSSODescriptor></EntityDescriptor>"#,
        escape(entity)
    )
}
