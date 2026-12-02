//! HTTP grant secrets use the same per-token encryption as persistent.js.
//! Only the presented sturdy ref, never the Mongo document alone, unlocks them.
use super::*;
use base64::{
    alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
    Engine,
};
use chacha20::{cipher::StreamCipher, ChaCha20Legacy, KeyIvInit};

pub(super) fn parent_link(row: &Document) -> Document {
    let mut link = doc! {"id":row.get("parentToken").cloned()};
    if let Some(key) = row.get("parentTokenKey") {
        link.insert("key", key);
    }
    link
}

fn crypt(secret: &str, mut bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
    // Legacy sturdy refs use both base64 alphabets and can have nonzero pad bits.
    let codec = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let normalized = secret.replace('-', "+").replace('_', "/");
    let decoded = codec
        .decode(normalized)
        .map_err(|_| Error::GrainUnavailable)?;
    let mut key = [0; 32];
    let n = decoded.len().min(key.len());
    key[..n].copy_from_slice(&decoded[..n]);
    ChaCha20Legacy::new(&key.into(), &Default::default()).apply_keystream(&mut bytes);
    Ok(bytes)
}

pub(super) fn encrypt(key: &str, value: &str) -> Result<Bson, Error> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.resize(bytes.len().max(32), 0);
    Ok(Bson::Binary(mongodb::bson::Binary {
        subtype: mongodb::bson::spec::BinarySubtype::Generic,
        bytes: crypt(key, bytes)?,
    }))
}

fn decrypt(key: &str, value: &Bson) -> Result<String, Error> {
    let Bson::Binary(binary) = value else {
        return Err(Error::GrainUnavailable);
    };
    let mut bytes = crypt(key, binary.bytes.clone())?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(|_| Error::GrainUnavailable)
}

fn credential(auth: &mut Document) -> Result<Option<&mut Bson>, Error> {
    if auth.len() != 1 {
        return Err(Error::GrainUnavailable);
    }
    if auth.contains_key("none") {
        return Ok(None);
    }
    if auth.contains_key("basic") {
        return auth
            .get_document_mut("basic")
            .map_err(|_| Error::GrainUnavailable)?
            .get_mut("password")
            .map(Some)
            .ok_or(Error::GrainUnavailable);
    }
    for name in ["bearer", "refresh"] {
        if auth.contains_key(name) {
            return Ok(auth.get_mut(name));
        }
    }
    Err(Error::GrainUnavailable)
}

#[derive(Clone, PartialEq)]
pub(crate) struct HttpGrant {
    pub url: String,
    pub authorization: HttpAuth,
    pub template: Document,
}
#[derive(Clone, PartialEq)]
pub(crate) enum HttpAuth {
    None,
    Bearer(String),
    Basic(String, String),
    Refresh(String),
}

// Each encrypted link proves knowledge of the next parent secret.
pub(super) fn root_secret(
    secret: &str,
    parents: &[Document],
    mut template: Option<&mut Document>,
) -> Result<Option<String>, Error> {
    let mut key = Some(secret.to_owned());
    for link in parents {
        key = match (key, link.get("key")) {
            (Some(key), Some(value)) => {
                let raw = decrypt(&key, value)?;
                if Some(token_hash(&raw).as_str()) != link.get_str("id").ok() {
                    return Err(Error::GrainUnavailable);
                }
                if let Some(template) = template.take() {
                    template.insert("parentTokenKey", &raw);
                }
                Some(raw)
            }
            _ => None,
        };
    }
    Ok(key)
}

impl HttpGrant {
    pub(super) fn open(
        secret: &str,
        parents: &[Document],
        mut http: Document,
        mut template: Document,
    ) -> Result<Self, Error> {
        let key = root_secret(secret, parents, Some(&mut template))?;
        let url = http
            .get_str("url")
            .map_err(|_| Error::GrainUnavailable)?
            .to_owned();
        let authorization = if http.contains_key("auth") {
            let auth = http
                .get_document_mut("auth")
                .map_err(|_| Error::GrainUnavailable)?;
            if let Some(slot) = credential(auth)? {
                // Meteor leaves an empty bearer token untouched.
                if slot.as_str() != Some("") {
                    *slot = decrypt(key.as_deref().ok_or(Error::GrainUnavailable)?, slot)?.into();
                }
            }
            if let Ok(basic) = auth.get_document("basic") {
                HttpAuth::Basic(
                    basic
                        .get_str("username")
                        .map_err(|_| Error::GrainUnavailable)?
                        .into(),
                    basic
                        .get_str("password")
                        .map_err(|_| Error::GrainUnavailable)?
                        .into(),
                )
            } else if let Ok(value) = auth.get_str("refresh") {
                HttpAuth::Refresh(value.into())
            } else if let Some(value) = auth.get_str("bearer").ok().filter(|s| !s.is_empty()) {
                HttpAuth::Bearer(value.into())
            } else {
                HttpAuth::None
            }
        } else {
            HttpAuth::None
        };
        if parents.is_empty() {
            template.insert("frontendRef", doc! {"http":http});
        }
        Ok(Self {
            url,
            authorization,
            template,
        })
    }
}

// Re-encrypt the in-memory template under its new sturdy ref before insertion.
pub(super) fn seal_template(template: &mut Document, secret: &str) -> Result<(), Error> {
    if let Some(parent) = template.get_mut("parentTokenKey") {
        *parent = encrypt(secret, parent.as_str().ok_or(Error::GrainUnavailable)?)?;
    } else if let Ok(http) = template
        .get_document_mut("frontendRef")
        .and_then(|r| r.get_document_mut("http"))
    {
        if let Ok(auth) = http.get_document_mut("auth") {
            if let Some(slot) = credential(auth)? {
                *slot = encrypt(secret, slot.as_str().ok_or(Error::GrainUnavailable)?)?;
            }
        }
    }
    Ok(())
}

impl Repository {
    pub(crate) async fn save_encrypted_grant(
        &self,
        mut template: Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        let secret = super::super::new_sturdy_ref()?;
        seal_template(&mut template, &secret)?;
        self.save_grant(
            template,
            owner,
            crate::repository::app_services::GrantSource::Powerbox,
            secret,
        )
        .await
    }

    pub(crate) async fn http_oauth_client(
        &self,
        provider: &str,
    ) -> Result<(String, String), Error> {
        let row = self
            .find(
                "meteor_accounts_loginServiceConfiguration",
                doc! {"service":provider},
            )
            .await?
            .ok_or(Error::Invalid("OAuth provider is not configured."))?;
        let field = |key| {
            row.get_str(key)
                .ok()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or(Error::Invalid("OAuth provider is not configured."))
        };
        Ok((field("clientId")?, field("secret")?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bearer_omits_authorization() {
        let grant = HttpGrant::open(
            "unused",
            &[],
            doc! {"url":"https://example.test", "auth":{"bearer":""}},
            Document::new(),
        )
        .unwrap();
        assert!(matches!(grant.authorization, HttpAuth::None));
    }

    #[test]
    fn root_credentials_survive_resaving_under_a_different_secret() {
        let key = super::super::super::new_sturdy_ref().unwrap();
        let next = super::super::super::new_sturdy_ref().unwrap();
        for auth in [
            doc! {"none":Bson::Null},
            doc! {"bearer":"token"},
            doc! {"basic":{"username":"alice","password":"short"}},
            doc! {"refresh":"test-refresh"},
        ] {
            let plain =
                doc! {"frontendRef":{"http":{"url":"https://example.test/api","auth":auth}}};
            let mut sealed = plain.clone();
            seal_template(&mut sealed, &key).unwrap();
            let open = |secret: &str, row: &Document| {
                HttpGrant::open(
                    secret,
                    &[],
                    at(row, "frontendRef.http")
                        .unwrap()
                        .as_document()
                        .unwrap()
                        .clone(),
                    row.clone(),
                )
                .unwrap()
            };
            let grant = open(&key, &sealed);
            assert_eq!(plain, grant.template);
            let mut saved = grant.template;
            seal_template(&mut saved, &next).unwrap();
            if !matches!(grant.authorization, HttpAuth::None) {
                assert_ne!(saved, sealed);
            }
            assert_eq!(open(&next, &saved).template, plain);
        }
    }
}
