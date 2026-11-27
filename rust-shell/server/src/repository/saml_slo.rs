//! IdP-initiated single logout over the signed HTTP-Redirect binding.
use super::{error::storage_error, hash, writes::commit_once_more_if_unknown, Error, Repository};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::bson::{doc, DateTime, Document};
use quick_xml::escape::escape;
use reqwest::Url;
use roxmltree::Node;
use saml_rs::{raw::HttpRequest, BrowserInput, LogoutRequest};

const INVALID: Error = Error::Invalid("Invalid SAML logout request.");
const PROTOCOL: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const ASSERTION: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const WINDOW_MS: i64 = 300_000;

// A NameID is scoped to its issuer, format and qualifiers. XML values cannot
// contain NUL, so the separators preserve these boundaries before hashing.
pub(super) fn subject_key(issuer: &str, name: Node<'_, '_>) -> Result<String, Error> {
    let id = name.text().filter(|id| !id.is_empty()).ok_or(INVALID)?;
    if issuer.is_empty() || name.children().any(|n| n.is_element()) {
        return Err(INVALID);
    }
    Ok(hash(
        &[
            issuer,
            id,
            name.attribute("Format")
                .unwrap_or("urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified"),
            name.attribute("NameQualifier").unwrap_or(""),
            name.attribute("SPNameQualifier").unwrap_or(""),
            name.attribute("SPProvidedID").unwrap_or(""),
        ]
        .join("\0"),
    ))
}

struct Request {
    id: String,
    subject: String,
    indexes: Vec<String>,
    applies_until: DateTime,
    relay: Option<String>,
}

fn verified_request(raw: String, cert: String, location: String) -> Result<Request, Error> {
    // Parse only literal binding parameter names so the signed octets and
    // URL-decoded fields always identify the same parameters.
    if !raw.split('&').all(|pair| {
        pair.split_once('=').is_some_and(|(k, _)| {
            matches!(k, "SAMLRequest" | "SigAlg" | "Signature" | "RelayState")
        })
    }) {
        return Err(INVALID);
    }
    let input =
        HttpRequest::try_from(BrowserInput::<LogoutRequest>::redirect(raw)).map_err(|_| INVALID)?;
    let get = |key| {
        input
            .query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let alg = get("SigAlg").ok_or(INVALID)?;
    if !matches!(
        alg,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"
            | "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384"
            | "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512"
            | "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256"
            | "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384"
            | "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha512"
    ) || !saml_rs::crypto::verify_message_signature(
        input.octet_string.as_deref().ok_or(INVALID)?,
        get("Signature").ok_or(INVALID)?,
        &cert,
        alg,
    )
    .map_err(|_| INVALID)?
    {
        return Err(INVALID);
    }
    let bytes = STANDARD
        .decode(get("SAMLRequest").ok_or(INVALID)?)
        .map_err(|_| INVALID)?;
    let xml = miniz_oxide::inflate::decompress_to_vec_with_limit(&bytes, 100 * 1024)
        .map_err(|_| INVALID)?;
    let document = roxmltree::Document::parse(std::str::from_utf8(&xml).map_err(|_| INVALID)?)
        .map_err(|_| INVALID)?;
    let root = document.root_element();
    let now = DateTime::now().timestamp_millis();
    let instant = DateTime::parse_rfc3339_str(root.attribute("IssueInstant").ok_or(INVALID)?)
        .map_err(|_| INVALID)?
        .timestamp_millis();
    if !root.has_tag_name((PROTOCOL, "LogoutRequest"))
        || root.attribute("Version") != Some("2.0")
        || root.attribute("Destination") != Some(&location)
        || now.abs_diff(instant) > WINDOW_MS as u64
    {
        return Err(INVALID);
    }
    let applies_until = root
        .attribute("NotOnOrAfter")
        .map(DateTime::parse_rfc3339_str)
        .transpose()
        .map_err(|_| INVALID)?
        .unwrap_or_else(|| DateTime::from_millis(instant.saturating_add(WINDOW_MS)));
    if applies_until.timestamp_millis() <= now {
        return Err(INVALID);
    }
    // An unsupported child could carry a session restriction. Reject it before
    // interpreting the absence of SessionIndex as a subject-wide logout.
    if root.children().filter(Node::is_element).any(|node| {
        !node.has_tag_name((ASSERTION, "Issuer"))
            && !node.has_tag_name((ASSERTION, "NameID"))
            && !node.has_tag_name((PROTOCOL, "SessionIndex"))
    }) {
        return Err(INVALID);
    }
    let child = |tag| {
        let mut nodes = root.children().filter(|n| n.has_tag_name((ASSERTION, tag)));
        let first = nodes.next().ok_or(INVALID)?;
        if nodes.next().is_some() {
            return Err(INVALID);
        }
        Ok(first)
    };
    let issuer = child("Issuer")?.text().ok_or(INVALID)?;
    let subject = subject_key(issuer, child("NameID")?)?;
    let indexes = root
        .children()
        .filter(|n| n.has_tag_name((PROTOCOL, "SessionIndex")))
        .map(|n| {
            n.text()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or(INVALID)
        })
        .collect::<Result<_, _>>()?;
    Ok(Request {
        id: root
            .attribute("ID")
            .filter(|s| !s.is_empty())
            .ok_or(INVALID)?
            .into(),
        subject,
        applies_until,
        indexes,
        relay: get("RelayState").map(str::to_owned),
    })
}

impl Repository {
    pub async fn provider_saml_logout(&self, query: String, origin: &str) -> Result<String, Error> {
        let config = self.saml_config().await?;
        let location = format!("{origin}/auth/saml/logout");
        let cert = config.certificate.clone();
        let request = tokio::task::spawn_blocking(move || verified_request(query, cert, location))
            .await
            .map_err(|_| Error::Unavailable)??;
        let mut destination = Url::parse(&config.logout_endpoint)
            .map_err(|_| Error::Invalid("Configure the SAML provider HTTPS logout URL."))?;
        if destination.scheme() != "https"
            || !destination.username().is_empty()
            || destination.password().is_some()
            || destination.fragment().is_some()
            || destination.query_pairs().any(|(k, _)| {
                matches!(
                    k.as_ref(),
                    "SAMLRequest" | "SAMLResponse" | "RelayState" | "Signature" | "SigAlg"
                )
            })
        {
            return Err(Error::Invalid("Invalid SAML provider logout URL."));
        }
        let now = DateTime::now();
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let xml = format!(
            r#"<samlp:LogoutResponse xmlns:samlp="{PROTOCOL}" ID="_{:032x}" Version="2.0" IssueInstant="{}" Destination="{}" InResponseTo="{}"><saml:Issuer xmlns:saml="{ASSERTION}">{}</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status></samlp:LogoutResponse>"#,
            u128::from_be_bytes(nonce),
            now.try_to_rfc3339_string()
                .map_err(|_| Error::Unavailable)?,
            escape(destination.as_str()),
            escape(&request.id),
            escape(&config.issuer)
        );
        destination.query_pairs_mut().append_pair(
            "SAMLResponse",
            &STANDARD.encode(miniz_oxide::deflate::compress_to_vec(xml.as_bytes(), 6)),
        );
        if let Some(relay) = request.relay {
            destination
                .query_pairs_mut()
                .append_pair("RelayState", &relay);
        }

        // A duplicate delivery may be acknowledged, but must never sign out
        // sessions established after the first successful processing.
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("slo.begin"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("slo.begin"))?;
        // Credential publication writes the same provider setting. A concurrent
        // sign-in either sees this receipt or conflicts with the logout transaction.
        let settings = self.db.collection::<Document>("settings");
        let enabled = settings
            .update_one(
                doc! {"_id":"saml","value":true},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .session(&mut tx)
            .await
            .map_err(storage_error("slo.enabled"))?;
        if enabled.matched_count != 1
            || self
                .policy_setting(&mut tx, "samlPublicCert")
                .await?
                .and_then(|v| v.as_str().map(str::to_owned))
                .as_ref()
                != Some(&config.certificate)
        {
            return Err(INVALID);
        }
        let receipt = format!("logout:{}", hash(&request.id));
        let record = doc! {
            "samlSubject":&request.subject, "indexes":&request.indexes,
            "appliesUntil":request.applies_until,
            "expires":request.applies_until.max(DateTime::from_millis(now.timestamp_millis()+2*WINDOW_MS+1000)),
        };
        let first = self
            .db
            .collection::<Document>("rustShellSamlAttempts")
            .update_one(doc! {"_id":receipt}, doc! {"$setOnInsert":record})
            .upsert(true)
            .session(&mut tx)
            .await
            .map_err(storage_error("slo.receipt"))?;
        if first.upserted_id.is_some() {
            let mut filter = doc! {"samlSubject":request.subject};
            if !request.indexes.is_empty() {
                filter.insert("samlSessionIndexes", doc! {"$in":request.indexes});
            }
            self.db
                .collection::<Document>("rustShellLinkedSessions")
                .delete_many(filter)
                .session(&mut tx)
                .await
                .map_err(storage_error("slo.sessions"))?;
        }
        commit_once_more_if_unknown(&mut tx).await?;
        Ok(destination.into())
    }
}
