//! HTTP Powerbox cards. The selected canonical URL stays bound to its server-side card.
use super::*;
use crate::{powerbox::descriptor::Clause, sandstorm_capnp::api_session_capnp::api_session};
use capnp::traits::HasTypeId;
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::BTreeMap;

use crate::oauth::{HttpCredential, Provider};
#[derive(Clone)]
pub(crate) enum HttpChoice {
    Custom,
    Direct(String),
    OAuth {
        url: String,
        provider: Provider,
        scopes: Vec<String>,
    },
}

fn suggestion(value: Option<&[u8]>) -> capnp::Result<Option<HttpChoice>> {
    let Some(value) = value else { return Ok(None) };
    let msg = capnp::serialize::read_message(value, crate::transport::options())?;
    let tag = msg.get_root::<api_session::powerbox_tag::Reader>()?;
    let raw = tag.get_canonical_url()?.to_str()?;
    let Ok(url) = Url::parse(raw) else {
        return Ok(None);
    };
    // Suggested URLs are displayed. Credentials may only be entered by the user.
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Ok(None);
    }
    if let Some(provider) = Provider::http_api(&url).filter(|_| tag.has_oauth_scopes()) {
        let scopes = tag
            .get_oauth_scopes()?
            .iter()
            .map(|s| {
                let name = s.get_name()?.to_str()?;
                if name.is_empty()
                    || !name.bytes().all(|b| {
                        b == 0x21 || (0x23..=0x5b).contains(&b) || (0x5d..=0x7e).contains(&b)
                    })
                {
                    return Err(capnp::Error::failed("Invalid OAuth scope".into()));
                }
                Ok(name.to_owned())
            })
            .collect::<capnp::Result<Vec<_>>>()?;
        Ok(Some(HttpChoice::OAuth {
            url: raw.into(),
            provider,
            scopes,
        }))
    } else {
        Ok(Some(HttpChoice::Direct(raw.into())))
    }
}

// All tags in one clause must offer the same card. OAuth scopes in a conjunction
// are cumulative. Across alternatives retain the preferred match for each card.
fn choices(clauses: &[Clause]) -> Result<Vec<HttpChoice>, Error> {
    let mut options = BTreeMap::new();
    let mut excluded = std::collections::BTreeSet::new();
    for c in clauses
        .iter()
        .filter(|c| c.only(api_session::Client::TYPE_ID))
    {
        let mut tags = c
            .tags
            .iter()
            .map(|t| suggestion(t.value.as_deref()))
            .collect::<capnp::Result<Vec<_>>>()
            .map_err(|_| Error::Invalid("Invalid HTTP service query."))?
            .into_iter();
        let mut suggested = tags.next().flatten();
        for tag in tags {
            let agrees = match (suggested.as_mut(), tag) {
                (Some(HttpChoice::Direct(a)), Some(HttpChoice::Direct(b))) => *a == b,
                (
                    Some(HttpChoice::OAuth { url, scopes, .. }),
                    Some(HttpChoice::OAuth {
                        url: b,
                        scopes: other,
                        ..
                    }),
                ) if *url == b => {
                    scopes.extend(other);
                    true
                }
                _ => false,
            };
            if !agrees {
                suggested = None;
                break;
            }
        }
        for mut choice in std::iter::once(HttpChoice::Custom).chain(suggested) {
            let key = match &mut choice {
                HttpChoice::Custom => (0, String::new()),
                HttpChoice::Direct(url) => (1, url.clone()),
                HttpChoice::OAuth { url, scopes, .. } => {
                    scopes.sort();
                    scopes.dedup();
                    (2, url.clone())
                }
            };
            match c.quality {
                Quality::Unacceptable => {
                    excluded.insert(key);
                }
                Quality::Preferred => {
                    options.insert(key, choice);
                }
                Quality::Acceptable => {
                    options.entry(key).or_insert(choice);
                }
            }
        }
    }
    Ok(options
        .into_iter()
        .filter_map(|(k, v)| (!excluded.contains(&k)).then_some(v))
        .collect())
}
impl Repository {
    pub(super) async fn http_choices(
        &self,
        tx: &mut ClientSession,
        clauses: &[Clause],
    ) -> Result<Vec<(HttpChoice, Value)>, Error> {
        let mut result = Vec::new();
        for choice in choices(clauses)? {
            let card = match &choice {
                HttpChoice::Custom => json!({"title":"Connect to a URL","urlInput":true}),
                HttpChoice::Direct(url) => json!({"title":url}),
                HttpChoice::OAuth {
                    provider, scopes, ..
                } => {
                    let enabled = self.policy_setting(tx, provider.name()).await?
                        == Some(Bson::Boolean(true));
                    json!({"title":if *provider==Provider::Github{"Connect to GitHub"}else{"Connect to Google"},"oauthProvider":provider.name(),"detail":scopes.join(", "),"disabledReason":if enabled{""}else{"An administrator must enable this sign-in provider before it can be used."}})
                }
            };
            result.push((choice, card));
        }
        Ok(result)
    }
}
pub(super) fn reference(
    input: &str,
    credential: Option<&HttpCredential>,
    token: &str,
) -> Result<Document, Error> {
    let invalid = || Error::Invalid("Enter a complete HTTP or HTTPS URL.");
    let mut url = Url::parse(input.trim()).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err(invalid());
    }
    let auth = if let Some(credential) = credential {
        if Provider::http_api(&url).is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        match credential {
            HttpCredential::Bearer(value) => doc! {"bearer":super::http::encrypt(token,value)?},
            HttpCredential::Refresh(value) => doc! {"refresh":super::http::encrypt(token,value)?},
        }
    } else if url.password().is_some() || !url.username().is_empty() {
        if url.fragment().is_some() {
            return Err(Error::Invalid(
                "Choose one authentication method for this URL.",
            ));
        }
        let decode = |s: &str| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8()
                .map(|s| s.into_owned())
                .map_err(|_| invalid())
        };
        let username = decode(url.username())?;
        let password = decode(url.password().ok_or(Error::Invalid(
            "Include a password for basic authentication.",
        ))?)?;
        url.set_username("").map_err(|_| invalid())?;
        url.set_password(None).map_err(|_| invalid())?;
        doc! {"basic":{"username":username,"password":super::http::encrypt(token,&password)?}}
    } else if let Some(fragment) = url.fragment() {
        let encrypted = super::http::encrypt(token, fragment)?;
        url.set_fragment(None);
        doc! {"bearer":encrypted}
    } else {
        doc! {"none":Bson::Null}
    };
    let base = if url.path() == "/" && url.query().is_none() {
        url.as_str().trim_end_matches('/')
    } else {
        url.as_str()
    };
    Ok(doc! {"url":base,"auth":auth})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::powerbox::descriptor::Tag;

    fn tag(url: &str, scopes: Option<&[&str]>) -> Tag {
        let mut m = capnp::message::Builder::new_default();
        let mut tag = m.init_root::<api_session::powerbox_tag::Builder>();
        tag.set_canonical_url(url);
        if let Some(scopes) = scopes {
            let mut list = tag.init_oauth_scopes(scopes.len() as u32);
            for (i, scope) in scopes.iter().enumerate() {
                list.reborrow().get(i as u32).set_name(*scope);
            }
        }
        Tag {
            id: api_session::Client::TYPE_ID.to_string(),
            value: Some(capnp::serialize::write_message_to_words(&m)),
        }
    }

    #[test]
    fn compounds_merge_scopes_and_exclusions_win() {
        let url = "https://api.github.com";
        let clauses = [
            Clause {
                quality: Quality::Acceptable,
                tags: vec![
                    tag(url, Some(&["read:user"])),
                    tag(url, Some(&["repo", "read:user"])),
                ],
            },
            Clause {
                quality: Quality::Unacceptable,
                tags: vec![tag("https://example.test", None)],
            },
            Clause {
                quality: Quality::Preferred,
                tags: vec![tag("https://example.test", None)],
            },
        ];
        let choices = choices(&clauses).unwrap();
        assert!(
            matches!(choices.as_slice(),[HttpChoice::OAuth{provider:Provider::Github,scopes,..}] if scopes==&["read:user","repo"])
        );
    }

    #[test]
    fn urls_and_credentials_round_trip_through_claim() {
        let token = crate::repository::new_sturdy_ref().unwrap();
        let cases = [
            ("https://example.test", None),
            ("https://al%69ce:p%3Ass@example.test/api", None),
            ("https://example.test/api#bearer", None),
            (
                "https://api.github.com",
                Some(HttpCredential::Bearer("oauth-access".into())),
            ),
            (
                "https://www.googleapis.com/drive",
                Some(HttpCredential::Refresh("oauth-refresh".into())),
            ),
        ];
        for (i, (input, credential)) in cases.into_iter().enumerate() {
            let http = reference(input, credential.as_ref(), &token).unwrap();
            let stored = Url::parse(http.get_str("url").unwrap()).unwrap();
            assert!(
                stored.username().is_empty()
                    && stored.password().is_none()
                    && stored.fragment().is_none()
            );
            let grant = HttpGrant::open(&token, &[], http, Document::new()).unwrap();
            match (i, grant.authorization) {
                (0, HttpAuth::None) => assert_eq!(grant.url, "https://example.test"),
                (1, HttpAuth::Basic(user, pass)) => {
                    assert_eq!((user.as_str(), pass.as_str()), ("alice", "p:ss"))
                }
                (2, HttpAuth::Bearer(s)) => assert_eq!(s, "bearer"),
                (3, HttpAuth::Bearer(s)) => assert_eq!(s, "oauth-access"),
                (4, HttpAuth::Refresh(s)) => assert_eq!(s, "oauth-refresh"),
                _ => panic!("wrong authentication for HTTP choice"),
            }
        }
        assert!(reference("https://u:p@example.test/#key", None, &token).is_err());
    }
}
