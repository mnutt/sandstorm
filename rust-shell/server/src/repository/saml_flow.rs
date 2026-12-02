//! Browser-bound SAML authentication attempts for both login and account linking.
use super::{
    error::storage_error,
    hash,
    presentation::string,
    saml::{SamlIdentity, SamlSession},
    Error, Repository,
};
use crate::oauth::Authorization;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::TryStreamExt;
use mongodb::bson::{self, doc, DateTime, Document};
use quick_xml::escape::escape;
use reqwest::Url;
use roxmltree::Node;

const INVALID: Error = Error::Invalid("SAML authorization is invalid or has expired.");
const ASSERTION: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const PROTOCOL: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const BEARER: &str = "urn:oasis:names:tc:SAML:2.0:cm:bearer";

pub(super) struct Config {
    pub(super) logout_endpoint: String,
    endpoint: Url,
    pub(super) issuer: String,
    pub(super) certificate: String,
}
pub struct ConfirmedSaml {
    pub(super) identity: SamlIdentity,
    selector: Document,
}

impl Config {
    pub(super) fn fingerprint(&self) -> String {
        hash(&format!(
            "{}\0{}\0{}",
            self.endpoint, self.issuer, self.certificate
        ))
    }
}
impl Repository {
    pub(super) async fn saml_config(&self) -> Result<Config, Error> {
        let mut rows = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":["saml","samlEntityId","samlPublicCert","samlEntryPoint","samlLogout"]}})
            .await
            .map_err(storage_error("saml.settings"))?;
        let mut values = Document::new();
        while let Some(row) = rows
            .try_next()
            .await
            .map_err(storage_error("saml.settings"))?
        {
            if let (Ok(key), Some(value)) = (row.get_str("_id"), row.get("value")) {
                values.insert(key, value.clone());
            }
        }
        self.parse_saml_config(values)
    }

    fn parse_saml_config(&self, values: Document) -> Result<Config, Error> {
        if !values.get_bool("saml").unwrap_or(false) {
            return Err(Error::Invalid("SAML sign-in is disabled."));
        }
        let invalid =
            Error::Invalid("Configure the SAML signing certificate and HTTPS sign-in endpoint.");
        let endpoint =
            Url::parse(&string(&values, "samlEntryPoint")).map_err(|_| invalid.clone())?;
        let cert = string(&values, "samlPublicCert");
        if cert.trim().is_empty()
            || endpoint.scheme() != "https"
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
            || endpoint.query_pairs().any(|(k, _)| k == "SAMLRequest")
        {
            return Err(invalid);
        }
        let issuer = self
            .saml_entity_id(values.get_str("samlEntityId").ok())?
            .to_owned();
        Ok(Config {
            logout_endpoint: string(&values, "samlLogout"),
            issuer,
            endpoint,
            certificate: cert,
        })
    }
    fn saml_attempts(&self) -> mongodb::Collection<Document> {
        self.db.collection("rustShellSamlAttempts")
    }
    pub async fn start_saml(&self, binding: &str, origin: &str) -> Result<Authorization, Error> {
        let config = self.saml_config().await?;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|_| Error::Unavailable)?;
        let request = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
        let id = format!("_rust_{}", hash(&request));
        let now = DateTime::now();
        let instant = now
            .try_to_rfc3339_string()
            .map_err(|_| Error::Unavailable)?;
        let callback = format!("{origin}/auth/saml/callback");
        let xml = format!(
            r#"<samlp:AuthnRequest xmlns:samlp="{PROTOCOL}" ID="{id}" Version="2.0" IssueInstant="{instant}" ProtocolBinding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST" AssertionConsumerServiceURL="{}" Destination="{}"><saml:Issuer xmlns:saml="{ASSERTION}">{}</saml:Issuer><samlp:NameIDPolicy AllowCreate="true" Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent"/></samlp:AuthnRequest>"#,
            escape(&callback),
            escape(config.endpoint.as_str()),
            escape(&config.issuer)
        );
        let fingerprint = config.fingerprint();
        let mut url = config.endpoint;
        url.query_pairs_mut().append_pair(
            "SAMLRequest",
            &STANDARD.encode(miniz_oxide::deflate::compress_to_vec(xml.as_bytes(), 6)),
        );
        let attempt = doc! {
            "_id":id, "binding":hash(binding), "config":fingerprint,
            "expires":DateTime::from_millis(now.timestamp_millis() + 300_000),
        };
        self.saml_attempts()
            .insert_one(attempt)
            .await
            .map_err(storage_error("saml.start"))?;
        Ok(Authorization {
            request,
            url: url.into(),
            pending: false,
        })
    }
    pub async fn accept_saml(
        &self,
        encoded: String,
        origin: &str,
    ) -> Result<(String, String), Error> {
        let config = self.saml_config().await?;
        let fingerprint = config.fingerprint();
        let callback = format!("{origin}/auth/saml/callback");
        let (id, identity) =
            tokio::task::spawn_blocking(move || verify(encoded, config, &callback))
                .await
                .map_err(|_| Error::Unavailable)??;
        let identity = bson::serialize_to_document(&identity).map_err(|_| INVALID)?;
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let receipt = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let pending = doc! {
            "_id":&id, "config":fingerprint, "expires":{"$gt":DateTime::now()},
            "identity":{"$exists":false},
        };
        let updated = self
            .saml_attempts()
            .update_one(
                pending,
                doc! {"$set":{"stagedIdentity":identity,"receipt":hash(&receipt)}},
            )
            .await
            .map_err(storage_error("saml.callback"))?;
        if updated.matched_count != 1 {
            return Err(INVALID);
        }
        Ok((id, receipt))
    }

    // The cross-site IdP POST cannot carry SameSite=Lax cookies. Its redirect
    // can. Only this second step makes the assertion available to the opener.
    pub async fn confirm_saml(
        &self,
        id: &str,
        receipt: &str,
        bindings: &[String],
    ) -> Result<(), Error> {
        let bindings: Vec<_> = bindings.iter().map(|binding| hash(binding)).collect();
        let result = self.saml_attempts().update_one(
            doc! {"_id":id,"receipt":hash(receipt),"binding":{"$in":bindings},"expires":{"$gt":DateTime::now()}},
            doc! {"$rename":{"stagedIdentity":"identity"},"$unset":{"receipt":""}},
        ).await.map_err(storage_error("saml.confirm"))?;
        if result.matched_count != 1 {
            return Err(INVALID);
        }
        Ok(())
    }

    pub async fn finish_saml(
        &self,
        binding: &str,
        key: &str,
    ) -> Result<Option<ConfirmedSaml>, Error> {
        let selector = doc! {"_id":format!("_rust_{}",hash(key)), "binding":hash(binding)};
        let mut live = selector.clone();
        live.insert("expires", doc! {"$gt":DateTime::now()});
        let row = self
            .saml_attempts()
            .find_one(live)
            .projection(doc! {"_id":0,"identity":1})
            .await
            .map_err(storage_error("saml.poll"))?
            .ok_or(INVALID)?;
        row.get("identity")
            .map(|value| {
                let identity = bson::deserialize_from_bson(value.clone()).map_err(|_| INVALID)?;
                Ok(ConfirmedSaml { identity, selector })
            })
            .transpose()
    }

    pub(super) async fn consume_saml(
        &self,
        tx: &mut mongodb::ClientSession,
        proof: &ConfirmedSaml,
    ) -> Result<(), Error> {
        let fingerprint = self.lock_saml_config(tx, false).await?.fingerprint();
        if fingerprint != proof.identity.session.provider {
            return Err(INVALID);
        }
        let mut selector = proof.selector.clone();
        selector.extend(doc! {"config":fingerprint,"identity":{"$exists":true},"expires":{"$gt":DateTime::now()}});
        let consumed = self
            .saml_attempts()
            .delete_one(selector)
            .session(tx)
            .await
            .map_err(storage_error("saml.consume"))?;
        if consumed.deleted_count != 1 {
            return Err(INVALID);
        }
        Ok(())
    }
    pub(super) async fn lock_saml_config(
        &self,
        tx: &mut mongodb::ClientSession,
        logout: bool,
    ) -> Result<Config, Error> {
        let keys: &[&str] = if logout {
            &[
                "saml",
                "samlEntityId",
                "samlPublicCert",
                "samlEntryPoint",
                "samlLogout",
            ]
        } else {
            &["saml", "samlEntityId", "samlPublicCert", "samlEntryPoint"]
        };
        // Lock the identity-defining settings as well as testing their values. This
        // serializes publication with both individual legacy edits and admin saves.
        let settings = self.db.collection::<Document>("settings");
        let mut values = Document::new();
        for &key in keys {
            let row = settings
                .find_one_and_update(doc! {"_id":key}, doc! {"$inc":{"rustShellRevision":1}})
                .upsert(matches!(key, "samlEntityId" | "samlLogout"))
                .projection(doc! {"value":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("saml.lock_settings"))?;
            if let Some(value) = row.and_then(|mut r| r.remove("value")) {
                values.insert(key, value);
            }
        }
        self.parse_saml_config(values)
    }

    pub async fn cancel_saml(&self, binding: &str, key: &str) -> Result<(), Error> {
        self.saml_attempts()
            .delete_one(doc! {"_id":format!("_rust_{}",hash(key)),"binding":hash(binding)})
            .await
            .map_err(storage_error("saml.cancel"))?;
        Ok(())
    }
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Result<Node<'a, 'i>, Error> {
    let mut nodes = node
        .children()
        .filter(|n| n.has_tag_name((ASSERTION, name)));
    let first = nodes.next().ok_or(INVALID)?;
    if nodes.next().is_some() {
        return Err(INVALID);
    }
    Ok(first)
}
fn check_time(node: Node<'_, '_>, now: DateTime) -> Result<(), Error> {
    for (key, lower) in [("NotBefore", true), ("NotOnOrAfter", false)] {
        if let Some(value) = node.attribute(key) {
            let time = DateTime::parse_rfc3339_str(value).map_err(|_| INVALID)?;
            if (lower && now < time) || (!lower && now >= time) {
                return Err(INVALID);
            }
        }
    }
    Ok(())
}
fn verify(
    encoded: String,
    config: Config,
    callback: &str,
) -> Result<(String, SamlIdentity), Error> {
    use saml_rs::{
        constants::ParserType,
        raw::{flow, Binding, FlowOptions, HttpRequest},
        XmlSignatureProfile,
    };
    let provider = config.fingerprint();
    let certificates = [config.certificate];
    let mut options = FlowOptions::default();
    options.binding = Some(Binding::Post);
    options.parser_type = Some(ParserType::SamlResponse);
    options.check_signature = true;
    options.signing_certs = &certificates;
    options.xml_signatures = XmlSignatureProfile::StrictRsaSha2;
    options.expected_audience = Some(&config.issuer);
    let verified = flow(
        &options,
        &HttpRequest::post(vec![("SAMLResponse".into(), encoded)]),
    )
    .map_err(|_| INVALID)?;
    let document = roxmltree::Document::parse(&verified.saml_content).map_err(|_| INVALID)?;
    let response = document.root_element();
    if !response.has_tag_name((PROTOCOL, "Response"))
        || response
            .attribute("Destination")
            .is_some_and(|d| d != callback)
    {
        return Err(INVALID);
    }
    let status = response
        .children()
        .find(|n| n.has_tag_name((PROTOCOL, "Status")))
        .and_then(|n| {
            n.children()
                .find(|n| n.has_tag_name((PROTOCOL, "StatusCode")))
        })
        .and_then(|n| n.attribute("Value"));
    if status != Some("urn:oasis:names:tc:SAML:2.0:status:Success") {
        return Err(INVALID);
    }
    let assertion = child(response, "Assertion")?;
    // Only consume the sole assertion in the verified protocol document.
    if document
        .descendants()
        .filter(|n| n.has_tag_name((ASSERTION, "Assertion")))
        .count()
        != 1
    {
        return Err(INVALID);
    }
    let statements: Vec<_> = assertion
        .children()
        .filter(|n| n.has_tag_name((ASSERTION, "AuthnStatement")))
        .collect();
    if statements.is_empty() {
        return Err(INVALID);
    }
    let mut deadline = None;
    for value in statements
        .iter()
        .filter_map(|n| n.attribute("SessionNotOnOrAfter"))
    {
        let time = DateTime::parse_rfc3339_str(value).map_err(|_| INVALID)?;
        if time <= DateTime::now() {
            return Err(INVALID);
        }
        deadline = Some(deadline.map_or(time, |previous: DateTime| previous.min(time)));
    }
    let conditions = child(assertion, "Conditions")?;
    let now = DateTime::now();
    check_time(conditions, now)?;
    let mut restrictions = 0;
    for restriction in conditions.children().filter(Node::is_element) {
        if restriction.has_tag_name((ASSERTION, "AudienceRestriction")) {
            restrictions += 1;
            if !restriction.children().any(|n| {
                n.has_tag_name((ASSERTION, "Audience")) && n.text() == Some(&config.issuer)
            }) {
                return Err(INVALID);
            }
        } else if !restriction.has_tag_name((ASSERTION, "OneTimeUse"))
            && !restriction.has_tag_name((ASSERTION, "ProxyRestriction"))
        {
            return Err(INVALID);
        }
    }
    if restrictions == 0 {
        return Err(INVALID);
    }
    let subject = child(assertion, "Subject")?;
    let confirmation = child(subject, "SubjectConfirmation")?;
    if confirmation.attribute("Method") != Some(BEARER) {
        return Err(INVALID);
    }
    let data = child(confirmation, "SubjectConfirmationData")?;
    check_time(data, now)?;
    let id = data
        .attribute("InResponseTo")
        .filter(|id| id.starts_with("_rust_"))
        .ok_or(INVALID)?;
    if data.attribute("Recipient") != Some(callback)
        || data.attribute("NotOnOrAfter").is_none()
        || response.attribute("InResponseTo").is_some_and(|r| r != id)
    {
        return Err(INVALID);
    }
    let name = child(subject, "NameID")?;
    let subject_id = super::saml_slo::simple_text(name)?;
    let issuer = super::saml_slo::simple_text(child(assertion, "Issuer")?)?;
    let format = name.attribute("Format");
    if format.is_some_and(|f| f.ends_with(":transient")) {
        return Err(INVALID);
    }
    let mut attrs = std::collections::HashMap::new();
    for statement in assertion
        .children()
        .filter(|n| n.has_tag_name((ASSERTION, "AttributeStatement")))
    {
        for attr in statement
            .children()
            .filter(|n| n.has_tag_name((ASSERTION, "Attribute")))
        {
            if let (Some(key), Some(value)) = (
                attr.attribute("Name"),
                attr.children()
                    .find(|n| n.has_tag_name((ASSERTION, "AttributeValue")))
                    .and_then(|n| n.text()),
            ) {
                attrs.insert(key, value);
            }
        }
    }
    let email = [
        "email",
        "mail",
        "urn:oid:0.9.2342.19200300.100.1.3",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
    ]
    .iter()
    .find_map(|key| attrs.get(key).copied())
    .or_else(|| {
        format
            .filter(|f| f.ends_with(":emailAddress"))
            .map(|_| subject_id)
    })
    .filter(|v| !v.is_empty())
    .ok_or(INVALID)?;
    Ok((
        id.into(),
        SamlIdentity {
            session: SamlSession {
                subject: super::saml_slo::subject_key(issuer, name)?,
                session_indexes: statements
                    .iter()
                    .filter_map(|n| n.attribute("SessionIndex").map(str::to_owned))
                    .collect(),
                deadline,
                provider,
                issuer: issuer.into(),
                qualifier: name.attribute("NameQualifier").map(str::to_owned),
                sp_qualifier: name.attribute("SPNameQualifier").map(str::to_owned),
                sp_provided_id: name.attribute("SPProvidedID").map(str::to_owned),
                name_id: subject_id.into(),
                name_id_format: format.map(str::to_owned),
            },
            email: email.into(),
            display_name: attrs
                .get("displayName")
                .or_else(|| attrs.get("http://schemas.microsoft.com/identity/claims/displayname"))
                .map(|v| v.to_string()),
        },
    ))
}

#[cfg(test)]
mod tests;
