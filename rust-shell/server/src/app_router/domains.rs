//! Foreign hosts may be registered standalone domains or DNS aliases for a published grain.
use super::public_error;
use axum::http::uri::Authority;
use hickory_resolver::{
    net::{DnsError, NetError},
    proto::{op::ResponseCode, rr::RData},
    TokioResolver,
};

pub(crate) struct ForeignHost {
    pub(crate) authority: Authority,
    pub(crate) hostname: String,
}

impl ForeignHost {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.contains('@') {
            return None;
        }
        let authority: Authority = raw.parse().ok()?;
        let host = authority.host();
        let suffix = &raw[host.len()..];
        if host.is_empty() {
            return None;
        }
        if !suffix.is_empty() {
            let port = suffix.strip_prefix(':')?;
            if !port.bytes().all(|byte| byte.is_ascii_digit()) || authority.port_u16().is_none() {
                return None;
            }
        }
        let hostname = host.to_ascii_lowercase();
        Some(Self {
            authority,
            hostname,
        })
    }
}

#[derive(Default)]
pub(crate) struct PublishingDns(tokio::sync::OnceCell<TokioResolver>);

impl PublishingDns {
    pub async fn public_id(&self, host: &ForeignHost) -> capnp::Result<Option<String>> {
        let resolver = self
            .0
            .get_or_try_init(|| async {
                // Reading the system resolver configuration may block. A DNS configuration
                // failure must not prevent the gateway from serving its built-in hosts.
                tokio::task::spawn_blocking(|| {
                    let mut builder = TokioResolver::builder_tokio()?;
                    builder.options_mut().cache_size = 0; // The gateway owns the 30-second cache.
                    builder.build()
                })
                .await
                .map_err(public_error)?
                .map_err(public_error)
            })
            .await?;
        let name = format!(
            "sandstorm-www.{}.",
            host.hostname.strip_suffix('.').unwrap_or(&host.hostname)
        );
        match resolver.txt_lookup(name).await {
            Ok(answer) => public_id(answer.answers().iter().map(|record| &record.data)).map(Some),
            Err(NetError::Dns(DnsError::NoRecordsFound(records)))
                if matches!(
                    records.response_code,
                    ResponseCode::NXDomain | ResponseCode::NoError
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(public_error(e)),
        }
    }
}

fn public_id<'a>(answers: impl Iterator<Item = &'a RData>) -> capnp::Result<String> {
    let mut records = answers.filter_map(|data| match data {
        RData::TXT(txt) => Some(txt),
        _ => None,
    });
    match (records.next(), records.next()) {
        (Some(txt), None) => String::from_utf8(txt.txt_data.concat()).map_err(public_error),
        _ => Err(public_error("Expected exactly one publishing TXT record")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::rr::rdata::TXT;

    #[test]
    fn canonicalizes_foreign_authorities() {
        for raw in ["Site.Example", "SITE.example:443", "site.example:8443"] {
            assert_eq!(ForeignHost::parse(raw).unwrap().hostname, "site.example");
        }
        for raw in [
            "",
            ":443",
            "user@site.example",
            "@site.example:443",
            "site.example:",
            "site.example:https",
            "site.example:65536",
        ] {
            assert!(ForeignHost::parse(raw).is_none(), "{raw}");
        }
        assert_eq!(ForeignHost::parse("[::1]:8443").unwrap().hostname, "[::1]");
    }

    #[test]
    fn joins_chunks_of_one_txt_record() {
        let txt = RData::TXT(TXT::try_new([b"public".as_slice(), b"id"].into_iter()).unwrap());
        assert_eq!(public_id([&txt].into_iter()).unwrap(), "publicid");
        assert!(public_id([&txt, &txt].into_iter()).is_err());
        assert!(public_id([].into_iter()).is_err());
    }
    #[tokio::test]
    async fn follows_the_publishing_dns_contract() {
        use hickory_resolver::{
            config::{NameServerConfig, ResolverConfig},
            proto::{
                op::Message,
                rr::{Record, RecordType},
            },
        };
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
        let dns = PublishingDns(tokio::sync::OnceCell::new_with(Some(resolver)));
        for (host, code, expected) in [
            ("site.example.com", ResponseCode::NoError, Some("publicid")),
            ("absent.example.com", ResponseCode::NXDomain, None),
            ("empty.example.com", ResponseCode::NoError, None),
        ] {
            let foreign_host =
                ForeignHost::parse(&format!("{}:8443", host.to_uppercase())).unwrap();
            let answer = async {
                let mut buf = [0; 4096];
                let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
                let request = Message::from_vec(&buf[..n]).unwrap();
                let query = &request.queries[0];
                assert_eq!(query.query_type(), RecordType::TXT);
                assert_eq!(
                    query.name().to_ascii().to_lowercase(),
                    format!("sandstorm-www.{host}.")
                );
                let mut response =
                    Message::error_msg(request.metadata.id, request.metadata.op_code, code);
                response.add_query(query.clone());
                response.metadata.authoritative = true;
                if let Some(id) = expected {
                    response.add_answer(Record::from_rdata(
                        query.name().clone(),
                        30,
                        RData::TXT(TXT::try_from(id.to_owned()).unwrap()),
                    ));
                }
                socket
                    .send_to(&response.to_vec().unwrap(), peer)
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(dns.public_id(&foreign_host), answer)
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap().as_deref(), expected);
        }
    }
}
