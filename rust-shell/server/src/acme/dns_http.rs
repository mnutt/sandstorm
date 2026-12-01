//! Provider operations with Sandstorm-specific credential or cleanup conventions.
use super::failed;
use axum::body::{to_bytes, Body};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    Client, Method, RequestBuilder, Url,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub(super) enum HttpDns {
    Duck {
        client: Client,
        endpoint: Url,
        token: String,
    },
    Cloudflare {
        client: Client,
        zones: String,
    },
}

fn client(headers: HeaderMap) -> capnp::Result<Client> {
    crate::tls::certificate_client()
        .and_then(|b| {
            b.default_headers(headers)
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(std::io::Error::other)
        })
        .map_err(|_| failed("Could not initialize DNS provider client"))
}

async fn response(request: RequestBuilder) -> capnp::Result<axum::body::Bytes> {
    let response = request
        .send()
        .await
        .map_err(|_| failed("DNS provider request failed"))?;
    if !response.status().is_success() {
        return Err(failed("DNS provider rejected the request"));
    }
    to_bytes(Body::from_stream(response.bytes_stream()), 1024 * 1024)
        .await
        .map_err(|_| failed("Invalid DNS provider response"))
}

#[derive(Deserialize)]
struct Record {
    id: String,
    name: String,
    #[serde(default)]
    content: String,
    #[serde(default, rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Page {
    success: bool,
    result: Vec<Record>,
    result_info: Option<Pagination>,
}

#[derive(Deserialize)]
struct Pagination {
    total_pages: u32,
}

impl HttpDns {
    pub(super) fn duck(token: &str, endpoint: &str) -> capnp::Result<Self> {
        if !super::https_url(endpoint) {
            return Err(failed("DuckDNS requires an HTTPS endpoint"));
        }
        Ok(Self::Duck {
            client: client(HeaderMap::new())?,
            endpoint: Url::parse(endpoint).map_err(|_| failed("Invalid DuckDNS endpoint"))?,
            token: token.into(),
        })
    }
    pub(super) fn cloudflare(options: &Value) -> capnp::Result<Self> {
        let field = |k: &str| {
            options["client"]
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    options
                        .get(k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
        };
        let mut headers = HeaderMap::new();
        let mut set = |name: &'static str, value: &str| -> capnp::Result<()> {
            let mut value = HeaderValue::from_str(value)
                .map_err(|_| failed("Invalid Cloudflare credential"))?;
            value.set_sensitive(true);
            headers.insert(HeaderName::from_static(name), value);
            Ok(())
        };
        if let Some(token) = field("token") {
            set("authorization", &format!("Bearer {token}"))?;
        } else {
            set(
                "x-auth-email",
                field("email")
                    .ok_or_else(|| failed("Cloudflare requires a token or email and key"))?,
            )?;
            set(
                "x-auth-key",
                field("key").ok_or_else(|| failed("Missing Cloudflare API key"))?,
            )?;
        }
        Ok(Self::Cloudflare {
            client: client(headers)?,
            zones: "https://api.cloudflare.com/client/v4/zones".into(),
        })
    }

    pub(super) async fn change(
        &self,
        owner: &str,
        zone: &str,
        value: &str,
        remove: bool,
    ) -> capnp::Result<()> {
        match self {
            Self::Duck {
                client,
                endpoint,
                token,
            } => {
                let host = owner
                    .trim_end_matches('.')
                    .strip_prefix("_acme-challenge.")
                    .ok_or_else(|| failed("Invalid DuckDNS hostname"))?;
                let mut request = client.get(endpoint.clone()).query(&[
                    ("domains", host),
                    ("token", token),
                    ("txt", value),
                ]);
                if remove {
                    request = request.query(&[("clear", "true")]);
                }
                if response(request).await?.trim_ascii() != b"OK" {
                    return Err(failed("DuckDNS update failed"));
                }
            }
            Self::Cloudflare { client, zones } => {
                let page: Page = serde_json::from_slice(
                    &response(client.get(zones.as_str()).query(&[("name", zone)])).await?,
                )
                .map_err(|_| failed("Invalid Cloudflare zone response"))?;
                let id = page
                    .result
                    .iter()
                    .find(|r| r.name.eq_ignore_ascii_case(zone))
                    .filter(|r| page.success && valid_id(&r.id))
                    .ok_or_else(|| failed("Cloudflare DNS zone unavailable"))?;
                let records = format!("{zones}/{}/dns_records", id.id);
                let name = owner.trim_end_matches('.');
                if remove {
                    // A TXT value may be returned with presentation-format quotes. List all
                    // pages before deleting, since deletion can shift the page boundaries.
                    let mut ids = Vec::new();
                    let mut number = 1u32;
                    loop {
                        let bytes = response(client.get(&records).query(&[
                            ("type", "TXT"),
                            ("name.exact", name),
                            ("per_page", "100"),
                            ("page", &number.to_string()),
                        ]))
                        .await?;
                        let page: Page = serde_json::from_slice(&bytes)
                            .map_err(|_| failed("Invalid Cloudflare DNS response"))?;
                        if !page.success {
                            return Err(failed("Cloudflare TXT lookup failed"));
                        }
                        for r in page.result {
                            let txt = r
                                .content
                                .strip_prefix('"')
                                .and_then(|s| s.strip_suffix('"'))
                                .unwrap_or(&r.content);
                            if r.kind == "TXT"
                                && r.name.eq_ignore_ascii_case(name)
                                && txt == value
                                && valid_id(&r.id)
                            {
                                ids.push(r.id);
                            }
                        }
                        if page
                            .result_info
                            .is_none_or(|info| number >= info.total_pages)
                        {
                            break;
                        }
                        number += 1;
                    }
                    for id in ids {
                        response(client.request(Method::DELETE, format!("{records}/{id}"))).await?;
                    }
                } else {
                    response(
                        client
                            .post(records)
                            .json(&json!({"type":"TXT","name":name,"content":value,"ttl":120})),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }
}
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, Query},
        routing::{delete, get},
        Json, Router,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    #[tokio::test]
    async fn cloudflare_removes_only_the_matching_txt_across_pages() {
        const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let result = deleted.clone();
        let app = Router::new()
            .route(
                "/zones",
                get(|| async {
                    Json(json!({"success":true,"result":[{"name":"example.test","id":ZONE}]}))
                }),
            )
            .route(
                "/zones/{zone}/dns_records",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let (kind, content) = if q["page"] == "1" {
                        ("TXT", "keep")
                    } else {
                        ("TXT", "\"verify\"")
                    };
                    Json(
                        json!({"success":true,"result_info":{"total_pages":2},"result":[
                {"id":ID,"name":"_acme-challenge.example.test","type":kind,"content":content},
                {"id":ZONE,"name":"other.example.test","type":"TXT","content":"verify"}]}),
                    )
                }),
            )
            .route(
                "/zones/{zone}/dns_records/{id}",
                delete(move |Path((zone, id)): Path<(String, String)>| async move {
                    assert_eq!(zone, ZONE);
                    result.lock().unwrap().push(id);
                    "{}"
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let zones = format!("http://{}/zones", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        HttpDns::Cloudflare {
            client: Client::new(),
            zones,
        }
        .change(
            "_acme-challenge.example.test.",
            "example.test",
            "verify",
            true,
        )
        .await
        .unwrap();
        assert_eq!(*deleted.lock().unwrap(), [ID]);
        server.abort();
    }
}
