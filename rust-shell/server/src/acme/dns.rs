//! DNS-01 providers available to the local certificate administration capability.
use super::{dns_http::HttpDns, failed};
use crate::{repository::Repository, sandcats::ManagedDns};
use dns_update::{
    providers::{google_cloud_dns::GoogleCloudDnsConfig, route53::Route53Config},
    DnsRecord, DnsRecordType, DnsUpdater,
};
use hickory_resolver::{proto::rr::RData, TokioResolver};
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

pub(super) enum Dns {
    Managed(ManagedDns),
    External(Box<External>),
}

impl Dns {
    pub(super) async fn configuration(
        repo: &Repository,
        base: &str,
    ) -> capnp::Result<mongodb::bson::Document> {
        use mongodb::bson::{doc, serialize_to_document};
        if let Ok(domain) = std::env::var("RUST_SHELL_SANDCATS_DOMAIN") {
            return Ok(
                doc! {"base":base, "domain":domain, "backend":std::env::var("SANDCATS_BACKEND").unwrap_or_default()},
            );
        }
        let (name, options) = repo
            .acme_challenge()
            .await
            .map_err(|_| failed("Could not read DNS challenge configuration"))?
            .ok_or_else(|| failed("Configure a DNS challenge provider before renewing"))?;
        Ok(
            doc! {"name":name,"options":serialize_to_document(&options).map_err(|_| failed("Invalid DNS provider options"))?},
        )
    }

    pub(super) async fn load(config: &mongodb::bson::Document) -> capnp::Result<Self> {
        let invalid = || failed("Invalid stored DNS configuration");
        if let Ok(domain) = config.get_str("domain") {
            return ManagedDns::load(
                config.get_str("base").map_err(|_| invalid())?,
                domain,
                config.get_str("backend").map_err(|_| invalid())?,
            )
            .map(Self::Managed)
            .map_err(|_| failed("Could not load managed DNS credentials"));
        }
        let name = config.get_str("name").map_err(|_| invalid())?;
        let options = serde_json::to_value(config.get_document("options").map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        let adapter = configured_provider(name.to_owned(), options).await?;
        Ok(Self::External(Box::new(External {
            adapter,
            resolver: resolver().await?,
            zones: HashMap::new(),
        })))
    }

    // Resolve once before recording the obligation. Recovery must address the original zone.
    pub(super) async fn zone(&mut self, host: &str) -> capnp::Result<String> {
        match self {
            Self::External(dns) => dns.zone(&format!("_acme-challenge.{host}.")).await,
            Self::Managed(_) => Ok(String::new()),
        }
    }

    pub(super) fn restore_zone(&mut self, host: &str, zone: &str) {
        if let Self::External(dns) = self {
            dns.zones
                .insert(format!("_acme-challenge.{host}."), zone.to_owned());
        }
    }

    pub(super) async fn retry_removal(&mut self, host: &str, value: &str) -> capnp::Result<()> {
        // These providers can only clear the whole slot. A delayed cleanup must
        // not clear a replacement that is already visible to DNS.
        let single_slot = match self {
            Self::Managed(dns) => dns.is_legacy(),
            Self::External(dns) => matches!(dns.adapter, Adapter::Http(HttpDns::Duck { .. })),
        };
        if single_slot {
            let owner = format!("_acme-challenge.{host}.");
            match resolver().await?.txt_lookup(owner).await {
                Ok(answer) if answer.answers().iter().any(|r| matches!(&r.data, RData::TXT(txt) if txt.txt_data.concat() != value.as_bytes())) => return Ok(()),
                Err(e) if !e.is_no_records_found() => return Err(failed("Could not check the current DNS challenge")),
                _ => (),
            }
        }
        self.challenge(host, value, true).await
    }
    pub(super) async fn challenge(
        &mut self,
        host: &str,
        value: &str,
        remove: bool,
    ) -> capnp::Result<()> {
        match self {
            Self::Managed(dns) => {
                dns.challenge(host, value, remove)
                    .await
                    .map_err(|_| failed("Managed DNS update failed"))?;
                if !remove && dns.is_legacy() {
                    wait_visible(
                        &resolver().await?,
                        &format!("_acme-challenge.{host}."),
                        value,
                    )
                    .await?;
                }
                Ok(())
            }
            Self::External(dns) => dns.challenge(host, value, remove).await,
        }
    }
}

pub(super) struct External {
    adapter: Adapter,
    resolver: TokioResolver,
    zones: HashMap<String, String>,
}

pub(super) enum Adapter {
    Cloud(Box<DnsUpdater>),
    Http(HttpDns),
}

impl External {
    async fn zone(&mut self, owner: &str) -> capnp::Result<String> {
        if !self.zones.contains_key(owner) {
            let zone = match self.resolver.soa_lookup(owner.to_owned()).await {
                Ok(answer) => answer
                    .answers()
                    .iter()
                    .find(|r| matches!(r.data, RData::SOA(_)))
                    .map(|r| r.name.to_utf8()),
                Err(err) => err.into_soa().map(|soa| soa.name.to_utf8()),
            }
            .ok_or_else(|| failed("Could not determine the authoritative DNS zone"))?;
            let zone = zone.trim_end_matches('.').to_ascii_lowercase();
            let name = owner.trim_end_matches('.');
            if zone.is_empty() || !(name == zone || name.ends_with(&format!(".{zone}"))) {
                return Err(failed("DNS returned an unrelated challenge zone"));
            }
            self.zones.insert(owner.to_owned(), zone);
        }
        Ok(self.zones[owner].clone())
    }
    async fn challenge(&mut self, host: &str, value: &str, remove: bool) -> capnp::Result<()> {
        let owner = format!("_acme-challenge.{host}.");
        let zone = &self.zone(&owner).await?;
        let records = vec![DnsRecord::TXT(value.to_owned())];
        let ty = DnsRecordType::TXT;
        let change = async {
            match &self.adapter {
                Adapter::Http(dns) => dns.change(&owner, zone, value, remove).await,
                Adapter::Cloud(dns) => {
                    let result = if remove {
                        dns.remove_from_rrset(&owner, ty, records, zone).await
                    } else {
                        dns.add_to_rrset(&owner, ty, 300, records, zone).await
                    };
                    result.map_err(|_| failed("DNS provider rejected the TXT update"))
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(120), change)
            .await
            .map_err(|_| failed("DNS provider timed out"))??;
        if !remove {
            wait_visible(&self.resolver, &owner, value).await?;
        }
        Ok(())
    }
}

async fn resolver() -> capnp::Result<TokioResolver> {
    tokio::task::spawn_blocking(|| {
        let mut builder = TokioResolver::builder_tokio()?;
        builder.options_mut().cache_size = 0;
        builder.build()
    })
    .await
    .map_err(|_| failed("DNS resolver task failed"))?
    .map_err(|_| failed("Could not initialize DNS resolver"))
}

async fn wait_visible(resolver: &TokioResolver, owner: &str, value: &str) -> capnp::Result<()> {
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            if let Ok(answer) = resolver.txt_lookup(owner).await {
                let visible = answer.answers().iter().any(|r| match &r.data {
                    RData::TXT(txt) => txt.txt_data.concat() == value.as_bytes(),
                    _ => false,
                });
                if visible {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
    .await
    .map_err(|_| failed("Timed out waiting for the DNS challenge to propagate"))?;
    Ok(())
}

// Certificate files and the system trust store may be on a slow filesystem.
pub(super) async fn configured_provider(name: String, options: Value) -> capnp::Result<Adapter> {
    tokio::task::spawn_blocking(move || provider(&name, &options))
        .await
        .map_err(|_| failed("Could not initialize DNS provider"))?
}

fn provider(name: &str, options: &Value) -> capnp::Result<Adapter> {
    let invalid = || failed("Invalid DNS provider options");
    let get = |key: &str| {
        options
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let required = |key| get(key).ok_or_else(invalid);
    let timeout = Some(Duration::from_secs(30));
    if !options.is_object() {
        return Err(invalid());
    }
    // Never send credentials for an operator's alternate endpoint to a vendor's production API.
    if name != "powerdns" && name != "duckdns" {
        if let Some(url) = get("baseUrl") {
            let official = match name {
                "desec" => "https://desec.io/api/v1",
                "digitalocean" => "https://api.digitalocean.com/v2/domains",
                "dnsimple" => "https://api.dnsimple.com/v2",
                "duckdns" => "https://www.duckdns.org/update",
                "godaddy" => "https://api.godaddy.com/v1",
                "namecheap" => "https://api.namecheap.com/xml.response",
                "namedotcom" => "https://api.name.com/v4",
                "vultr" => "https://api.vultr.com/v1/dns",
                "gandi" => "https://dns.api.gandi.net/api/v5",
                _ => "",
            };
            if url.trim_end_matches('/') != official {
                return Err(failed(
                    "This DNS provider requires its official API endpoint",
                ));
            }
        }
    }
    let adapter = match name {
        "cloudflare" => return HttpDns::cloudflare(options).map(Adapter::Http),
        "desec" => DnsUpdater::new_desec(required("token")?, timeout),
        "digitalocean" => DnsUpdater::new_digitalocean(required("token")?, timeout),
        "dnsimple" => {
            let id = get("account")
                .map(str::to_owned)
                .or_else(|| options["account"].as_u64().map(|n| n.to_string()))
                .ok_or_else(invalid)?;
            DnsUpdater::new_dnsimple(required("token")?, id, timeout)
        }
        "duckdns" => {
            return HttpDns::duck(
                required("token")?,
                get("baseUrl").unwrap_or("https://www.duckdns.org/update"),
            )
            .map(Adapter::Http)
        }
        "gandi" => DnsUpdater::new_gandiv5(required("token")?, timeout),
        "godaddy" => DnsUpdater::new_godaddy(required("key")?, required("secret")?, timeout),
        "namecheap" => DnsUpdater::new_namecheap(
            required("apiUser")?,
            required("apiKey")?,
            required("clientIp")?,
            get("username"),
            timeout,
        ),
        "namedotcom" => {
            DnsUpdater::new_namedotcom(required("username")?, required("token")?, timeout)
        }
        "vultr" => DnsUpdater::new_vultr(required("token")?, timeout),
        "powerdns" => {
            let url = required("baseUrl")?.trim_end_matches('/');
            let (base, server) = url.rsplit_once("/servers/").ok_or_else(invalid)?;
            if !super::https_url(base)
                || !base.ends_with("/api/v1")
                || server.is_empty()
                || !server
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
            {
                return Err(invalid());
            }
            DnsUpdater::new_pdns(required("token")?, Some(base), Some(server), timeout)
        }
        "route53" => DnsUpdater::new_route53(Route53Config {
            access_key_id: required("accessKeyId")?.into(),
            secret_access_key: required("secretAccessKey")?.into(),
            session_token: get("sessionToken").map(Into::into),
            region: get("region").map(Into::into),
            hosted_zone_id: get("hostedZoneId").map(Into::into),
            private_zone_only: Some(false),
            endpoint: None,
        }),
        "gcp" => {
            let from_file;
            let credentials = if let Some(path) = get("credentials") {
                use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(path)
                    .map_err(|_| failed("Could not open Google Cloud service-account file"))?;
                if !file
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                {
                    return Err(failed("Invalid Google Cloud service-account file"));
                }
                from_file =
                    serde_json::from_reader(file.take(1024 * 1024 + 1)).map_err(|_| invalid())?;
                &from_file
            } else {
                &options["credentials"]
            };
            if !["private_key", "client_email"]
                .iter()
                .all(|key| credentials[*key].as_str().is_some_and(|s| !s.is_empty()))
            {
                return Err(failed(
                    "Google Cloud DNS requires a service-account credentials object",
                ));
            }
            let project = get("projectId")
                .or_else(|| credentials["project_id"].as_str())
                .ok_or_else(invalid)?;
            DnsUpdater::new_google_cloud_dns(GoogleCloudDnsConfig {
                service_account_json: credentials.to_string(),
                project_id: project.into(),
                managed_zone: get("zonename").map(Into::into),
                private_zone: false,
                impersonate_service_account: None,
                request_timeout: timeout,
            })
        }
        _ => return Err(failed("Unknown DNS challenge provider")),
    };
    adapter
        .map(|a| Adapter::Cloud(Box::new(a)))
        .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn configures_only_the_bundled_providers() {
        for (name, options) in [
            (
                "cloudflare",
                json!({"client":{"key":"key","email":"x@example.test"}}),
            ),
            ("cloudflare", json!({"token":"token"})),
            ("desec", json!({"token":"token"})),
            ("digitalocean", json!({"token":"token"})),
            ("dnsimple", json!({"account":123,"token":"token"})),
            ("duckdns", json!({"token":"token"})),
            ("gandi", json!({"token":"token"})),
            (
                "gcp",
                json!({"credentials":{"client_email":"x@example.test","private_key":"example","project_id":"test"},"zonename":"zone"}),
            ),
            ("godaddy", json!({"key":"key","secret":"secret"})),
            (
                "namecheap",
                json!({"apiUser":"user","username":"owner","clientIp":"192.0.2.10","apiKey":"key"}),
            ),
            ("namedotcom", json!({"username":"user","token":"token"})),
            (
                "powerdns",
                json!({"baseUrl":"https://example.test/api/v1/servers/localhost","token":"key"}),
            ),
            (
                "route53",
                json!({"accessKeyId":"id","secretAccessKey":"secret","region":"us-east-1"}),
            ),
            ("vultr", json!({"token":"token"})),
        ] {
            provider(name, &options).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(provider(name, &json!({})).is_err(), "{name}");
        }
        assert!(provider("custom", &json!({"token":"test"})).is_err());
        assert!(provider(
            "digitalocean",
            &json!({"token":"test","baseUrl":"https://other.example"})
        )
        .is_err());
    }
    #[tokio::test]
    async fn publishes_observes_and_clears_a_duckdns_challenge() {
        use axum::{extract::Query, routing::get, Router};
        use hickory_resolver::{
            config::{NameServerConfig, ResolverConfig},
            proto::{
                op::{Message, ResponseCode},
                rr::{
                    rdata::{SOA, TXT},
                    Name, Record, RecordType,
                },
            },
        };
        use std::sync::{Arc, Mutex};
        let txt = Arc::new(Mutex::new(None::<String>));
        let view = txt.clone();
        let api = Router::new().route(
            "/update",
            get(
                move |Query(query): Query<HashMap<String, String>>| async move {
                    assert_eq!(query["domains"], "site.example.test");
                    assert_eq!(query["token"], "fixture-token");
                    assert_eq!(query["txt"], "fixture-value");
                    let mut record = view.lock().unwrap();
                    if query.contains_key("clear") {
                        assert_eq!(query["clear"], "true");
                        assert_eq!(record.take().as_deref(), Some("fixture-value"));
                    } else {
                        assert!(record.replace(query["txt"].clone()).is_none());
                    }
                    "OK"
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/update", listener.local_addr().unwrap());
        let http = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let mut ns = NameServerConfig::udp(addr.ip());
        ns.connections[0].port = addr.port();
        let resolver = TokioResolver::builder_with_config(
            ResolverConfig::from_name_servers(vec![ns]),
            Default::default(),
        )
        .build()
        .unwrap();
        let observed = txt.clone();
        let dns = tokio::spawn(async move {
            let mut first_txt = true;
            let mut buf = [0; 4096];
            loop {
                let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
                let req = Message::from_vec(&buf[..n]).unwrap();
                let q = &req.queries[0];
                assert_eq!(
                    q.name().to_ascii().to_ascii_lowercase(),
                    "_acme-challenge.site.example.test."
                );
                let mut res = Message::error_msg(
                    req.metadata.id,
                    req.metadata.op_code,
                    ResponseCode::NoError,
                );
                res.add_query(q.clone());
                res.metadata.authoritative = true;
                if q.query_type() == RecordType::SOA {
                    let zone = Name::from_ascii("example.test.").unwrap();
                    let soa = SOA::new(zone.clone(), zone.clone(), 1, 300, 300, 300, 1);
                    res.add_authority(Record::from_rdata(zone, 1, RData::SOA(soa)));
                } else {
                    assert_eq!(q.query_type(), RecordType::TXT);
                    let value = if std::mem::take(&mut first_txt) {
                        "previous-value".to_owned()
                    } else {
                        observed.lock().unwrap().clone().unwrap()
                    };
                    res.add_answer(Record::from_rdata(
                        q.name().clone(),
                        1,
                        RData::TXT(TXT::try_from(value).unwrap()),
                    ));
                }
                socket.send_to(&res.to_vec().unwrap(), peer).await.unwrap();
            }
        });
        let mut external = External {
            adapter: Adapter::Http(HttpDns::Duck {
                client: reqwest::Client::new(),
                endpoint: endpoint.parse().unwrap(),
                token: "fixture-token".into(),
            }),
            resolver,
            zones: HashMap::new(),
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            external
                .challenge("site.example.test", "fixture-value", false)
                .await
                .unwrap();
            external
                .challenge("site.example.test", "fixture-value", true)
                .await
                .unwrap();
        })
        .await
        .unwrap();
        assert!(txt.lock().unwrap().is_none());
        dns.abort();
        http.abort();
    }
}
