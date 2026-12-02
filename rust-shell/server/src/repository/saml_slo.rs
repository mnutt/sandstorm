//! IdP-initiated single logout over the signed HTTP-Redirect binding.
use super::{error::storage_error, hash, writes::commit_once_more_if_unknown, Error, Repository};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::bson::{doc, DateTime, Document};
use quick_xml::escape::escape;
use reqwest::Url;
use roxmltree::Node;
use saml_rs::{raw::HttpRequest, BrowserInput, LogoutRequest, LogoutResponse};

const INVALID: Error = Error::Invalid("Invalid SAML logout request.");
const PROTOCOL: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const ASSERTION: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const WINDOW_MS: i64 = 300_000;

// Refuse mixed or split content instead of using only a prefix of an identifier.
pub(super) fn simple_text<'a, 'i>(node: Node<'a, 'i>) -> Result<&'a str, Error> {
    let mut children = node.children();
    let text = children
        .next()
        .filter(Node::is_text)
        .and_then(|n| n.text())
        .filter(|s| !s.is_empty())
        .ok_or(INVALID)?;
    if children.next().is_some() {
        return Err(INVALID);
    }
    Ok(text)
}

// A NameID is scoped to its issuer, format and qualifiers. XML values cannot
// contain NUL, so the separators preserve these boundaries before hashing.
pub(super) fn subject_key(issuer: &str, name: Node<'_, '_>) -> Result<String, Error> {
    let id = simple_text(name)?;
    if issuer.is_empty() {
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

fn exactly_one<'a, 'i>(parent: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    let mut children = parent.children().filter(|n| n.has_tag_name((ns, name)));
    let first = children.next()?;
    children.next().is_none().then_some(first)
}

enum Message {
    Request,
    Response,
}
fn verified_xml(
    raw: String,
    cert: &str,
    message: Message,
) -> Result<(String, Option<String>), Error> {
    let field = match message {
        Message::Request => "SAMLRequest",
        Message::Response => "SAMLResponse",
    };
    // Parse only literal binding parameter names so the signed octets and
    // URL-decoded fields always identify the same parameters.
    if !raw.split('&').all(|pair| {
        pair.split_once('=')
            .is_some_and(|(k, _)| k == field || matches!(k, "SigAlg" | "Signature" | "RelayState"))
    }) {
        return Err(INVALID);
    }
    let input = match message {
        Message::Request => HttpRequest::try_from(BrowserInput::<LogoutRequest>::redirect(raw)),
        Message::Response => HttpRequest::try_from(BrowserInput::<LogoutResponse>::redirect(raw)),
    }
    .map_err(|_| INVALID)?;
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
        cert,
        alg,
    )
    .map_err(|_| INVALID)?
    {
        return Err(INVALID);
    }
    let bytes = STANDARD
        .decode(get(field).ok_or(INVALID)?)
        .map_err(|_| INVALID)?;
    let xml = miniz_oxide::inflate::decompress_to_vec_with_limit(&bytes, 100 * 1024)
        .map_err(|_| INVALID)?;
    Ok((
        String::from_utf8(xml).map_err(|_| INVALID)?,
        get("RelayState").map(str::to_owned),
    ))
}

fn verified_request(raw: String, cert: String, location: String) -> Result<Request, Error> {
    let (xml, relay) = verified_xml(raw, &cert, Message::Request)?;
    let document = roxmltree::Document::parse(&xml).map_err(|_| INVALID)?;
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
    let issuer = simple_text(child("Issuer")?)?;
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
        relay,
    })
}

pub(super) fn endpoint(value: &str) -> Result<Url, Error> {
    let destination = Url::parse(value)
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
    Ok(destination)
}

pub(super) struct Signer {
    key: Box<dyn rustls::sign::Signer>,
    revision: Revision,
    pub(super) certificate: String,
}

fn signing_error() -> Error {
    Error::Invalid("Configure a matching SAML service-provider RSA key and certificate.")
}

type Revision = ([u8; 32], [u8; 32]);
pub(super) type SignerCache =
    tokio::sync::Mutex<Option<(Revision, Result<std::sync::Arc<Signer>, Error>)>>;

fn signing_revision(key: &str, certificate: &str) -> Revision {
    use sha2::{Digest, Sha256};
    (
        Sha256::digest(key.as_bytes()).into(),
        Sha256::digest(certificate.as_bytes()).into(),
    )
}

impl Signer {
    fn from_pem(key: &str, certificate: &str) -> Result<Self, Error> {
        use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
        let revision = signing_revision(key, certificate);
        let der =
            CertificateDer::from_pem_slice(certificate.as_bytes()).map_err(|_| signing_error())?;
        let certificate = STANDARD.encode(der.as_ref());
        let der_key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|_| signing_error())?;
        let key = rustls::crypto::ring::sign::any_supported_type(&der_key)
            .map_err(|_| signing_error())?;
        let pair = rustls::sign::CertifiedKey::new(vec![der], key);
        pair.keys_match().map_err(|_| signing_error())?;
        let key = pair
            .key
            .choose_scheme(&[rustls::SignatureScheme::RSA_PKCS1_SHA256])
            .ok_or_else(signing_error)?;
        Ok(Self {
            key,
            certificate,
            revision,
        })
    }

    pub(super) async fn redirect(
        self: std::sync::Arc<Self>,
        url: Url,
        field: &'static str,
        xml: String,
        relay: Option<String>,
    ) -> Result<String, Error> {
        tokio::task::spawn_blocking(move || self.sign_redirect(url, field, &xml, relay.as_deref()))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    fn sign_redirect(
        &self,
        mut url: Url,
        field: &str,
        xml: &str,
        relay: Option<&str>,
    ) -> Result<String, Error> {
        const ALGORITHM: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
        let mut binding = url.clone();
        binding.set_query(None);
        binding.query_pairs_mut().append_pair(
            field,
            &STANDARD.encode(miniz_oxide::deflate::compress_to_vec(xml.as_bytes(), 6)),
        );
        if let Some(relay) = relay {
            binding.query_pairs_mut().append_pair("RelayState", relay);
        }
        binding.query_pairs_mut().append_pair("SigAlg", ALGORITHM);
        let octets = binding.query().ok_or(INVALID)?;
        let signature = STANDARD.encode(
            self.key
                .sign(octets.as_bytes())
                .map_err(|_| signing_error())?,
        );
        url.query_pairs_mut()
            .extend_pairs(binding.query_pairs())
            .append_pair("Signature", &signature);
        Ok(url.into())
    }
}

impl Repository {
    pub(super) async fn configured_saml_signer(
        &self,
    ) -> Result<Option<std::sync::Arc<Signer>>, Error> {
        let Some(row) = self
            .find("rustShellSamlKeys", doc! {"_id":"signing"})
            .await?
        else {
            return Ok(None);
        };
        let key = row.get_str("privateKey").map_err(|_| signing_error())?;
        let certificate = row.get_str("certificate").map_err(|_| signing_error())?;
        let revision = signing_revision(key, certificate);
        let mut cache = self.saml_signer_cache.lock().await;
        if let Some((previous, result)) = cache.as_ref() {
            if previous == &revision {
                return result.clone().map(Some);
            }
        }
        let result = tokio::task::spawn_blocking(move || {
            Signer::from_pem(
                row.get_str("privateKey").map_err(|_| signing_error())?,
                row.get_str("certificate").map_err(|_| signing_error())?,
            )
            .map(std::sync::Arc::new)
        })
        .await
        .map_err(|_| Error::Unavailable)?;
        *cache = Some((revision, result.clone()));
        result.map(Some)
    }

    async fn lock_signer_revision(
        &self,
        tx: &mut mongodb::ClientSession,
        expected: Revision,
    ) -> Result<(), Error> {
        // Operators may rotate this pair directly in Mongo without a version field.
        let row = self
            .db
            .collection::<Document>("rustShellSamlKeys")
            .find_one_and_update(
                doc! {"_id":"signing"},
                doc! {"$inc":{"rustShellRevision":1}},
            )
            .projection(doc! {"privateKey":1, "certificate":1})
            .session(tx)
            .await
            .map_err(storage_error("slo.lock_signer"))?
            .ok_or_else(signing_error)?;
        if signing_revision(
            row.get_str("privateKey").map_err(|_| signing_error())?,
            row.get_str("certificate").map_err(|_| signing_error())?,
        ) != expected
        {
            return Err(signing_error());
        }
        Ok(())
    }

    pub(super) async fn saml_signer(&self) -> Result<std::sync::Arc<Signer>, Error> {
        self.configured_saml_signer()
            .await?
            .ok_or_else(signing_error)
    }
    pub async fn finish_saml_logout(&self, query: String, origin: &str) -> Result<(), Error> {
        let config = self.saml_config().await?;
        let destination = format!("{origin}/auth/saml/logout/response");
        let fingerprint = config.fingerprint();
        let (id, issuer, success) = tokio::task::spawn_blocking(move || {
            let (xml, _) = verified_xml(query, &config.certificate, Message::Response)?;
            let document = roxmltree::Document::parse(&xml).map_err(|_| INVALID)?;
            let root = document.root_element();
            let instant =
                DateTime::parse_rfc3339_str(root.attribute("IssueInstant").ok_or(INVALID)?)
                    .map_err(|_| INVALID)?;
            if !root.has_tag_name((PROTOCOL, "LogoutResponse"))
                || root.attribute("Version") != Some("2.0")
                || root.attribute("Destination") != Some(&destination)
                || root.attribute("ID").is_none_or(str::is_empty)
                || DateTime::now()
                    .timestamp_millis()
                    .abs_diff(instant.timestamp_millis())
                    > WINDOW_MS as u64
            {
                return Err(INVALID);
            }
            let issuer = simple_text(exactly_one(root, ASSERTION, "Issuer").ok_or(INVALID)?)?;
            let status = exactly_one(root, PROTOCOL, "Status")
                .and_then(|n| exactly_one(n, PROTOCOL, "StatusCode"))
                .ok_or(INVALID)?;
            let success = status.attribute("Value").ok_or(INVALID)?
                == "urn:oasis:names:tc:SAML:2.0:status:Success"
                && !status
                    .children()
                    .any(|n| n.has_tag_name((PROTOCOL, "StatusCode")));
            Ok((
                root.attribute("InResponseTo").ok_or(INVALID)?.to_owned(),
                issuer.to_owned(),
                success,
            ))
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        let row = self.db.collection::<Document>("rustShellSamlAttempts").find_one_and_delete(doc!{
            "_id":format!("sp-logout:{id}"), "issuer":issuer,"config":fingerprint,"expires":{"$gt":DateTime::now()}
        }).await.map_err(storage_error("slo.finish"))?;
        if row.is_none() {
            return Err(INVALID);
        }
        if !success {
            return Err(Error::Invalid("Signed out of Sandstorm. The identity provider reported that logout did not complete."));
        }
        Ok(())
    }

    async fn apply_saml_logout(
        &self,
        tx: &mut mongodb::ClientSession,
        request: &Request,
        now: DateTime,
    ) -> Result<(), Error> {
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
            .session(&mut *tx)
            .await
            .map_err(storage_error("slo.receipt"))?;
        if first.upserted_id.is_some() {
            let mut filter = doc! {"saml.subject":&request.subject};
            if !request.indexes.is_empty() {
                filter.insert("saml.sessionIndexes", doc! {"$in":&request.indexes});
            }
            let mut links = self
                .db
                .collection::<Document>("rustShellLinkedSessions")
                .find(filter)
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("slo.sessions"))?;
            while let Some(row) = links
                .next(&mut *tx)
                .await
                .transpose()
                .map_err(storage_error("slo.sessions"))?
            {
                let key = row.get_str("_id").map_err(|_| Error::Unavailable)?;
                self.revoke_linked_session_by_key(tx, key).await?;
            }
        }
        Ok(())
    }

    pub async fn provider_saml_logout(&self, query: String, origin: &str) -> Result<String, Error> {
        let config = self.saml_config().await?;
        let location = format!("{origin}/auth/saml/logout");
        let cert = config.certificate.clone();
        let request = tokio::task::spawn_blocking(move || verified_request(query, cert, location))
            .await
            .map_err(|_| Error::Unavailable)??;
        let now = DateTime::now();
        let destination = endpoint(&config.logout_endpoint)?;
        let signer = self.saml_signer().await?;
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
        let revision = signer.revision;
        let response = signer
            .redirect(destination, "SAMLResponse", xml, request.relay.clone())
            .await?;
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
        let current = self.lock_saml_config(&mut tx, true).await?;
        if current.fingerprint() != config.fingerprint()
            || current.logout_endpoint != config.logout_endpoint
        {
            return Err(INVALID);
        }
        self.lock_signer_revision(&mut tx, revision).await?;
        self.apply_saml_logout(&mut tx, &request, now).await?;
        commit_once_more_if_unknown(&mut tx).await?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::endpoint;
    use super::{hash, DateTime, Document, Repository, Request};
    use crate::repository::{test_replica::fixture, token_hash};
    use mongodb::bson::doc;

    pub(super) async fn seed_saml_link(
        repo: &Repository,
        cookie: &str,
        subject: &str,
        indexes: &[&str],
    ) {
        let key = hash(cookie);
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .insert_one(doc! {
                "_id":&key,"saml":{"subject":subject,"sessionIndexes":indexes.to_vec()}
            })
            .await
            .unwrap();
        repo.db.collection::<Document>("sessions").insert_one(doc! {
            "_id":cookie,"rustOwnerLogin":&key,"powerboxRequest":{"requestingSession":"requester"},
            "powerboxView":{"fulfill":{"token":cookie}}
        }).await.unwrap();
        repo.db
            .collection::<Document>("apiTokens")
            .insert_one(doc! {
                "_id":token_hash(cookie),"owner":{"clientPowerboxRequest":{"sessionId":"requester"}}
            })
            .await
            .unwrap();
    }

    async fn apply_request(repo: &Repository, request: &Request) {
        let mut tx = repo.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        repo.apply_saml_logout(&mut tx, request, DateTime::now())
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();
    }

    pub(super) async fn assert_session(repo: &Repository, cookie: &str, present: bool) {
        for (collection, id) in [
            ("rustShellLinkedSessions", hash(cookie)),
            ("sessions", cookie.to_owned()),
            ("apiTokens", token_hash(cookie)),
        ] {
            assert_eq!(
                repo.find(collection, doc! {"_id":id})
                    .await
                    .unwrap()
                    .is_some(),
                present,
                "{collection} for {cookie}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn slo_scopes_cleanup_to_matching_links_and_applies_receipt_once() {
        let (_dir, _process, repo) = fixture().await;
        seed_saml_link(&repo, "first", "subject", &["a", "b"]).await;
        seed_saml_link(&repo, "second", "subject", &["b"]).await;
        seed_saml_link(&repo, "other-index", "subject", &["c"]).await;
        seed_saml_link(&repo, "other-subject", "unrelated", &["b"]).await;
        let request = Request {
            id: "indexed".into(),
            subject: "subject".into(),
            indexes: vec!["b".into()],
            applies_until: DateTime::from_millis(DateTime::now().timestamp_millis() + 60_000),
            relay: None,
        };
        apply_request(&repo, &request).await;
        assert_session(&repo, "first", false).await;
        assert_session(&repo, "second", false).await;
        assert_session(&repo, "other-index", true).await;
        assert_session(&repo, "other-subject", true).await;

        seed_saml_link(&repo, "later", "subject", &["b"]).await;
        apply_request(&repo, &request).await;
        assert_session(&repo, "later", true).await;

        let subject_only = Request {
            id: "subject-wide".into(),
            indexes: Vec::new(),
            ..request
        };
        apply_request(&repo, &subject_only).await;
        assert_session(&repo, "later", false).await;
        assert_session(&repo, "other-index", false).await;
        assert_session(&repo, "other-subject", true).await;
    }

    #[test]
    fn logout_rejects_unsafe_or_ambiguous_destinations() {
        for url in [
            "http://idp.test/logout",
            "https://user@idp.test/logout",
            "https://idp.test/logout#fragment",
            "https://idp.test/logout?SAMLRequest=old",
            "https://idp.test/logout?Signature=old",
        ] {
            assert!(endpoint(url).is_err());
        }
    }
}

#[cfg(test)]
mod signing_tests;
