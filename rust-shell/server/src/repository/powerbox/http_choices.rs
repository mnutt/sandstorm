//! HTTP Powerbox cards. The selected canonical URL stays bound to its server-side card.
use super::*;
use crate::powerbox::candidate::Candidate;
use crate::{powerbox::descriptor::Clause, sandstorm_capnp::api_session_capnp::api_session};
use capnp::traits::HasTypeId;
use reqwest::Url;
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

impl HttpChoice {
    fn url(&self) -> Option<&str> {
        match self {
            Self::Direct(url) | Self::OAuth { url, .. } => Some(url),
            Self::Custom => None,
        }
    }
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
#[derive(Clone)]
struct HttpRule {
    typed: bool,
    suggested: Option<HttpChoice>,
    quality: Quality,
}

impl HttpRule {
    fn covers(&self, other: &Self) -> bool {
        if self.typed && !other.typed {
            return false;
        }
        match (&self.suggested, &other.suggested) {
            (None, _) => true,
            (
                Some(HttpChoice::Direct(a)),
                Some(HttpChoice::Direct(b) | HttpChoice::OAuth { url: b, .. }),
            ) => a == b,
            (
                Some(HttpChoice::OAuth {
                    url: a, scopes: aa, ..
                }),
                Some(HttpChoice::OAuth {
                    url: b, scopes: bb, ..
                }),
            ) => a == b && aa.iter().all(|scope| bb.binary_search(scope).is_ok()),
            _ => false,
        }
    }
}

fn choices(clauses: &[Clause]) -> Result<Vec<(HttpChoice, Quality)>, Error> {
    use crate::powerbox::descriptor::best_rule;
    let mut rules = Vec::new();
    let mut suggestions = BTreeMap::new();
    for c in clauses
        .iter()
        .filter(|c| c.only(api_session::Client::TYPE_ID))
    {
        let mut suggested: Option<HttpChoice> = None;
        let mut conflict = false;
        for tag in &c.tags {
            let Some(next) = suggestion(tag.value.as_deref())
                .map_err(|_| Error::Invalid("Invalid HTTP service query."))?
            else {
                continue;
            };
            if suggested
                .as_ref()
                .is_some_and(|prior| prior.url() != next.url())
            {
                conflict = true;
                break;
            }
            match (&mut suggested, next) {
                (
                    Some(HttpChoice::OAuth { scopes, .. }),
                    HttpChoice::OAuth {
                        scopes: additional, ..
                    },
                ) => scopes.extend(additional),
                (Some(HttpChoice::OAuth { .. }), HttpChoice::Direct(_)) => (),
                (slot, next) => *slot = Some(next),
            }
        }
        if conflict {
            continue;
        }
        if let Some(HttpChoice::OAuth { scopes, .. }) = &mut suggested {
            scopes.sort();
            scopes.dedup();
        }
        if c.quality != Quality::Unacceptable {
            if let Some(choice) = &suggested {
                let key = match choice {
                    HttpChoice::Direct(url) => (url.clone(), None),
                    HttpChoice::OAuth { url, scopes, .. } => (url.clone(), Some(scopes.clone())),
                    HttpChoice::Custom => unreachable!(),
                };
                suggestions.entry(key).or_insert_with(|| choice.clone());
            }
        }
        rules.push(HttpRule {
            typed: !c.tags.is_empty(),
            suggested,
            quality: c.quality,
        });
    }
    let mut result = Vec::new();
    let best = |rules: Vec<&HttpRule>| {
        best_rule(rules, HttpRule::covers, |r| r.quality).map(|r| r.quality)
    };
    // A user may substitute a different destination for any accepted API.
    // Score the generic API and each canonical suggestion independently.
    let mut custom = best(rules.iter().filter(|r| r.suggested.is_none()).collect());
    for choice in suggestions.into_values() {
        let candidate = HttpRule {
            typed: true,
            suggested: Some(choice),
            quality: Quality::Acceptable,
        };
        let applicable = rules
            .iter()
            .filter(|rule| rule.covers(&candidate))
            .collect();
        if let Some(quality) = best(applicable) {
            if custom.is_none() || quality == Quality::Preferred {
                custom = Some(quality);
            }
            result.push((candidate.suggested.unwrap(), quality));
        }
    }
    if let Some(quality) = custom {
        result.insert(0, (HttpChoice::Custom, quality));
    }
    Ok(result)
}
impl Repository {
    pub(super) async fn http_choices(
        &self,
        tx: &mut ClientSession,
        clauses: &[Clause],
    ) -> Result<Vec<(HttpChoice, Candidate)>, Error> {
        let mut result = Vec::new();
        for (choice, quality) in choices(clauses)? {
            let mut card = match &choice {
                HttpChoice::Custom => Candidate {
                    url_input: true,
                    ..Candidate::titled("Connect to a URL")
                },
                HttpChoice::Direct(url) => Candidate::titled(url),
                HttpChoice::OAuth {
                    provider, scopes, ..
                } => {
                    let enabled = self.policy_setting(tx, provider.name()).await?
                        == Some(Bson::Boolean(true));
                    let (title, kind) = match provider {
                        Provider::Github => (
                            "Connect to GitHub",
                            crate::shell_capnp::HttpOAuthProvider::Github,
                        ),
                        Provider::Google => (
                            "Connect to Google",
                            crate::shell_capnp::HttpOAuthProvider::Google,
                        ),
                        Provider::Oidc => {
                            return Err(Error::Invalid("Unsupported HTTP authorization provider."))
                        }
                    };
                    let reason = if enabled {
                        ""
                    } else {
                        "An administrator must enable this sign-in provider before it can be used."
                    };
                    Candidate {
                        oauth_provider: Some(kind),
                        detail: scopes.join(", "),
                        disabled_reason: reason.into(),
                        ..Candidate::titled(title)
                    }
                }
            };
            card.preferred = quality == Quality::Preferred;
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
    fn compounds_merge_scopes_and_equal_specificity_prefers_best_quality() {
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
        assert!(choices.iter().any(
            |(choice, q)| matches!(choice,HttpChoice::Direct(url) if url=="https://example.test")
                && *q == Quality::Preferred
        ));
        assert!(
            choices.iter().any(|(choice,_)|matches!(choice,HttpChoice::OAuth{provider:Provider::Github,scopes,..} if scopes==&["read:user","repo"]))
        );
    }

    #[test]
    fn custom_url_requires_an_accepted_generic_api_or_suggestion() {
        let clauses = [
            Clause {
                tags: vec![tag("https://excluded.example", None)],
                quality: Quality::Unacceptable,
            },
            Clause {
                tags: vec![Tag {
                    id: api_session::Client::TYPE_ID.to_string(),
                    value: None,
                }],
                quality: Quality::Acceptable,
            },
            Clause {
                tags: vec![tag("https://suggested.example", None)],
                quality: Quality::Preferred,
            },
        ];
        assert!(choices(&clauses[..1]).unwrap().is_empty());
        assert!(matches!(
            choices(&clauses[..2]).unwrap().as_slice(),
            [(HttpChoice::Custom, Quality::Acceptable)]
        ));
        for query in [&clauses[2..], &clauses[..]] {
            assert!(matches!(choices(query).unwrap().as_slice(),
                [(HttpChoice::Custom, Quality::Preferred), (HttpChoice::Direct(url), Quality::Preferred)]
                    if url == "https://suggested.example"));
        }
    }

    #[test]
    fn oauth_scope_alternatives_remain_separate_on_the_same_endpoint() {
        let url = "https://api.github.com";
        let clauses = [
            Clause {
                tags: vec![tag(url, Some(&["read:org"]))],
                quality: Quality::Acceptable,
            },
            Clause {
                tags: vec![tag(url, Some(&["read:user"]))],
                quality: Quality::Acceptable,
            },
            Clause {
                tags: vec![tag(url, Some(&["repo", "read:user"]))],
                quality: Quality::Preferred,
            },
            Clause {
                tags: vec![tag(url, Some(&["repo", "read:user", "admin:org"]))],
                quality: Quality::Unacceptable,
            },
        ];
        let scoped: Vec<_> = choices(&clauses)
            .unwrap()
            .into_iter()
            .filter_map(|(choice, q)| match choice {
                HttpChoice::OAuth { scopes, .. } => Some((scopes, q)),
                _ => None,
            })
            .collect();
        assert_eq!(
            scoped,
            [
                (vec!["read:org".to_owned()], Quality::Acceptable),
                (vec!["read:user".to_owned()], Quality::Acceptable),
                (
                    vec!["read:user".to_owned(), "repo".to_owned()],
                    Quality::Preferred
                )
            ]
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
