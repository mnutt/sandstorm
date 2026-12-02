//! A persistent outbound ApiSession confined to its selected URL and grant.
use super::{error, Services};
use crate::{
    outbound_http::{server_client, SessionTransport},
    repository::{HttpAuth, HttpGrant, Repository},
    sandstorm_capnp::{
        api_session_capnp::api_session,
        api_session_impl_capnp::persistent_api_session,
        grain_capnp::ui_session,
        persistent_capnp::persistent,
        supervisor_capnp::{api_token_owner, system_persistent},
        web_session_capnp::web_session as web,
    },
};
use reqwest::{
    header::{self, HeaderMap},
    Method, Url,
};
use std::{cell::RefCell, future::Future, rc::Rc, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

#[derive(serde::Deserialize)]
struct Token {
    access_token: String,
    expires_in: Option<u64>,
}

type RefreshResult = capnp::Result<Arc<str>>;

#[derive(Default)]
struct CacheState {
    valid: Option<(Instant, Arc<str>)>,
    pending: Option<watch::Receiver<Option<RefreshResult>>>,
}

#[derive(Default)]
struct TokenCache(RefCell<CacheState>);
impl TokenCache {
    async fn get(
        &self,
        refresh: impl Future<Output = capnp::Result<Token>>,
    ) -> capnp::Result<Arc<str>> {
        let started = Instant::now();
        let sender = loop {
            let mut pending = {
                let mut cache = self.0.borrow_mut();
                if let Some((expiry, value)) = &cache.valid {
                    if Instant::now() < *expiry {
                        return Ok(value.clone());
                    }
                }
                if let Some(active) = cache.pending.as_ref().filter(|rx| rx.has_changed().is_ok()) {
                    active.clone()
                } else {
                    let (sender, receiver) = watch::channel(None);
                    cache.pending = Some(receiver);
                    break sender;
                }
            };
            // A cancelled leader drops its sender. A waiter then takes over using
            // its own refresh future. An uncacheable result still reaches all waiters.
            if let Ok(value) = pending.wait_for(Option::is_some).await {
                return value.as_ref().unwrap().clone();
            };
        };
        let result = refresh.await.and_then(|token| {
            if token.access_token.is_empty()
                || !token
                    .access_token
                    .bytes()
                    .all(|b| (0x21..=0x7e).contains(&b))
            {
                return Err(error("Invalid OAuth response"));
            }
            let value: Arc<str> = token.access_token.into();
            self.0.borrow_mut().valid = token
                .expires_in
                .and_then(|s| started.checked_add(Duration::from_secs(s)))
                .filter(|expiry| *expiry > Instant::now())
                .map(|expiry| (expiry, value.clone()));
            Ok(value)
        });
        self.0.borrow_mut().pending = None;
        sender.send_replace(Some(result.clone()));
        result
    }

    async fn dispatch(
        &self,
        refresh: Option<impl Future<Output = capnp::Result<Token>>>,
        prepare: impl Future<Output = capnp::Result<reqwest::RequestBuilder>>,
    ) -> capnp::Result<reqwest::Response> {
        let credential = match refresh {
            Some(exchange) => Some(self.get(exchange).await?),
            None => None,
        };
        // Acquire the policy-approved transport after any credential wait.
        let mut request = prepare.await?;
        if let Some(token) = &credential {
            request = request.bearer_auth(token.as_ref());
        }
        let response = request
            .send()
            .await
            .map_err(|_| error("Outbound HTTP request failed"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(rejected) = credential {
                let mut cache = self.0.borrow_mut();
                if cache
                    .valid
                    .as_ref()
                    .is_some_and(|(_, current)| Arc::ptr_eq(current, &rejected))
                {
                    cache.valid = None;
                }
            }
        }
        Ok(response)
    }
}

struct Body<'a> {
    mime: &'a str,
    encoding: &'a str,
    bytes: &'a [u8],
}

struct HttpSession {
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    grant: HttpGrant,
    access_token: TokenCache,
    transport: SessionTransport,
}
pub(crate) fn client(
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    grant: HttpGrant,
) -> capnp::capability::Client {
    let driver: persistent_api_session::Client = capnp_rpc::new_client(HttpSession {
        repo,
        services,
        grant,
        access_token: Default::default(),
        transport: Default::default(),
    });
    driver.client
}
impl HttpSession {
    async fn authorize(&self) -> capnp::Result<()> {
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        self.repo
            .check_powerbox_grant(&self.grant.template)
            .await
            .map_err(error)
    }

    async fn refresh(&self, base: &Url, refresh: &str) -> capnp::Result<Token> {
        use crate::oauth::Provider;
        let (provider, endpoint) = match Provider::http_api(base) {
            Some(Provider::Github) => ("github", "https://github.com/login/oauth/access_token"),
            Some(Provider::Google) => ("google", "https://www.googleapis.com/oauth2/v4/token"),
            _ => return Err(error("Unsupported OAuth service for this URL")),
        };
        let (id, secret) = self.repo.http_oauth_client(provider).await.map_err(error)?;
        let endpoint = Url::parse(endpoint).map_err(error)?;
        let client = server_client(&self.repo, &endpoint).await.map_err(error)?;
        self.authorize().await?;
        exchange_token(client.post(endpoint), &id, &secret, refresh).await
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        context: web::context::Reader<'_>,
        body: Option<Body<'_>>,
        mut out: web::response::Builder<'_>,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let url = request_url(&self.grant.url, path)?;
        let head = method == Method::HEAD;
        let headers = headers(context)?;
        let refresh = match &self.grant.authorization {
            HttpAuth::Refresh(token) => Some(self.refresh(&url, token)),
            _ => None,
        };
        let response = self
            .access_token
            .dispatch(refresh, async {
                let client = self
                    .transport
                    .client(&self.repo, &url)
                    .await
                    .map_err(error)?;
                self.authorize().await?;
                let mut request = client
                    .request(method, url.clone())
                    .header(header::USER_AGENT, "sandstorm app")
                    .headers(headers);
                match &self.grant.authorization {
                    HttpAuth::Basic(user, password) => {
                        request = request.basic_auth(user, Some(password))
                    }
                    HttpAuth::Bearer(value) => request = request.bearer_auth(value),
                    HttpAuth::None | HttpAuth::Refresh(_) => {}
                }
                if let Some(body) = body {
                    if !body.mime.is_empty() {
                        request = request.header(header::CONTENT_TYPE, body.mime);
                    }
                    if !body.encoding.is_empty() {
                        request = request.header(header::CONTENT_ENCODING, body.encoding);
                    }
                    request = request.body(body.bytes.to_vec());
                }
                Ok(request)
            })
            .await?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = if head || matches!(status, 204 | 205 | 301 | 302 | 303 | 304 | 307 | 308 | 412)
        {
            drop(response);
            Default::default()
        } else {
            read_body(response, RPC_BODY_BYTES).await?
        };
        self.authorize().await?;
        write_response(out.reborrow(), status, &headers, &bytes)?;
        if out.into_reader().total_size()?.word_count > RPC_CONTENT_WORDS as u64 {
            return Err(error("HTTP response exceeds the grain RPC message size"));
        }
        Ok(())
    }
}

// Match the C++ HTTP bridge's allowance for a single RPC message and its envelope.
const RPC_CONTENT_WORDS: usize = capnp::message::DEFAULT_READER_OPTIONS
    .traversal_limit_in_words
    .unwrap()
    - 256;
const RPC_BODY_BYTES: usize = RPC_CONTENT_WORDS * 8;

async fn read_body(mut response: reqwest::Response, limit: usize) -> capnp::Result<Vec<u8>> {
    let too_large = || error("HTTP response exceeds the grain RPC message size");
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| error("Incomplete HTTP response"))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn exchange_token(
    request: reqwest::RequestBuilder,
    id: &str,
    secret: &str,
    refresh: &str,
) -> capnp::Result<Token> {
    let response = request
        .timeout(Duration::from_secs(30))
        .header(header::ACCEPT, "application/json")
        .form(&[
            ("client_id", id),
            ("client_secret", secret),
            ("refresh_token", refresh),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .map_err(|_| error("OAuth refresh failed"))?;
    if !response.status().is_success() {
        return Err(error("OAuth refresh failed"));
    }
    serde_json::from_slice(&read_body(response, RPC_BODY_BYTES).await?)
        .map_err(|_| error("Invalid OAuth response"))
}

fn request_url(base: &str, path: &str) -> capnp::Result<Url> {
    let original = Url::parse(base).map_err(|_| error("Invalid HTTP capability URL"))?;
    if original.fragment().is_some()
        || !original.username().is_empty()
        || original.password().is_some()
        || !matches!(original.scheme(), "https" | "http")
    {
        return Err(error("Invalid HTTP capability URL"));
    }
    if path.contains('#') {
        return Err(error("Invalid HTTP request path"));
    }
    let (child, query) = path.split_once('?').unwrap_or((path, ""));
    let mut url = original.clone();
    let prefix = original.path().strip_suffix('/').unwrap_or(original.path());
    if !child.is_empty() {
        url.set_path(&format!("{prefix}/{child}"));
        if url.path() != original.path()
            && !url
                .path()
                .strip_prefix(prefix)
                .is_some_and(|p| p.starts_with('/'))
        {
            return Err(error("Request path leaves the granted URL"));
        }
    }
    if !query.is_empty() {
        if let Some(fixed) = original.query().filter(|q| !q.is_empty()) {
            // A granted URL may carry a scope or credential. Preserve its values
            // even on servers that resolve duplicate parameter names differently.
            let keys: std::collections::HashSet<_> =
                original.query_pairs().map(|(k, _)| k).collect();
            url.set_query(Some(query));
            if url.query_pairs().any(|(key, _)| keys.contains(&key)) {
                return Err(error("Request query conflicts with the granted URL"));
            }
            url.set_query(Some(&format!("{fixed}&{query}")));
        } else {
            url.set_query(Some(query));
        }
    }
    Ok(url)
}

fn allowed(name: &str, patterns: capnp::text_list::Reader<'_>) -> bool {
    patterns
        .iter()
        .filter_map(|v| v.ok()?.to_str().ok())
        .any(|p| {
            p.strip_suffix('*')
                .map_or(p == name, |prefix| name.starts_with(prefix))
        })
}
fn headers(ctx: web::context::Reader<'_>) -> capnp::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    let mut accept = Vec::new();
    for value in ctx.get_accept()? {
        accept.push(format!(
            "{}; q={}",
            value.get_mime_type()?.to_str()?,
            value.get_q_value()
        ));
    }
    let accept = if ctx.has_accept() {
        accept.join(", ")
    } else {
        "*/*".into()
    };
    headers.insert(
        header::ACCEPT,
        accept.parse().map_err(|_| error("Invalid Accept header"))?,
    );
    let mut cookies = Vec::new();
    for c in ctx.get_cookies()? {
        cookies.push(format!(
            "{}={}",
            c.get_key()?.to_str()?,
            c.get_value()?.to_str()?
        ));
    }
    if !cookies.is_empty() {
        headers.insert(
            header::COOKIE,
            cookies
                .join("; ")
                .parse()
                .map_err(|_| error("Invalid cookie header"))?,
        );
    }
    use web::context::e_tag_precondition as pre;
    let condition = match ctx.get_e_tag_precondition().which()? {
        pre::None(()) => None,
        pre::Exists(()) => Some((header::IF_MATCH, "*".to_owned())),
        pre::DoesntExist(()) => Some((header::IF_NONE_MATCH, "*".to_owned())),
        pre::MatchesOneOf(tags) => Some((header::IF_MATCH, format_tags(tags?)?)),
        pre::MatchesNoneOf(tags) => Some((header::IF_NONE_MATCH, format_tags(tags?)?)),
    };
    if let Some((name, value)) = condition {
        headers.insert(
            name,
            value
                .parse()
                .map_err(|_| error("Invalid ETag precondition"))?,
        );
    }
    for h in ctx.get_additional_headers()? {
        let name = h.get_name()?.to_str()?.to_ascii_lowercase();
        if allowed(&name, web::context::HEADER_WHITELIST.get()?) {
            headers.append(
                header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| error("Invalid HTTP header name"))?,
                h.get_value()?
                    .to_str()?
                    .parse()
                    .map_err(|_| error("Invalid HTTP header value"))?,
            );
        }
    }
    Ok(headers)
}
fn format_tags(tags: capnp::struct_list::Reader<'_, web::e_tag::Owned>) -> capnp::Result<String> {
    tags.iter()
        .map(|tag| {
            Ok(format!(
                "{}{}",
                if tag.get_weak() { "W/" } else { "" },
                serde_json::to_string(tag.get_value()?.to_str()?).map_err(error)?
            ))
        })
        .collect::<capnp::Result<Vec<_>>>()
        .map(|v| v.join(", "))
}
impl ui_session::Server for HttpSession {}
impl api_session::Server for HttpSession {}
impl persistent_api_session::Server for HttpSession {}
impl system_persistent::Server for HttpSession {}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for HttpSession {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let p = params.get()?;
        if !p.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let secret = self
            .repo
            .save_encrypted_grant(self.grant.template.clone(), p.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(secret.as_bytes())
    }
}
impl web::Server for HttpSession {
    async fn get(
        self: Rc<Self>,
        params: web::GetParams,
        mut results: web::GetResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.request(
            if p.get_ignore_body() {
                Method::HEAD
            } else {
                Method::GET
            },
            p.get_path()?.to_str()?,
            p.get_context()?,
            None,
            results.get(),
        )
        .await
    }
    async fn post(
        self: Rc<Self>,
        params: web::PostParams,
        mut results: web::PostResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let content = p.get_content()?;
        self.request(
            Method::POST,
            p.get_path()?.to_str()?,
            p.get_context()?,
            Some(Body {
                mime: content.get_mime_type()?.to_str()?,
                encoding: content.get_encoding()?.to_str()?,
                bytes: content.get_content()?,
            }),
            results.get(),
        )
        .await
    }
    async fn put(
        self: Rc<Self>,
        params: web::PutParams,
        mut results: web::PutResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let content = p.get_content()?;
        self.request(
            Method::PUT,
            p.get_path()?.to_str()?,
            p.get_context()?,
            Some(Body {
                mime: content.get_mime_type()?.to_str()?,
                encoding: content.get_encoding()?.to_str()?,
                bytes: content.get_content()?,
            }),
            results.get(),
        )
        .await
    }
    async fn delete(
        self: Rc<Self>,
        params: web::DeleteParams,
        mut results: web::DeleteResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        self.request(
            Method::DELETE,
            p.get_path()?.to_str()?,
            p.get_context()?,
            None,
            results.get(),
        )
        .await
    }
}

fn write_response(
    mut out: web::response::Builder<'_>,
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
) -> capnp::Result<()> {
    use web::response::{ClientErrorCode as C, SuccessCode};
    let field = |name| {
        headers
            .get::<header::HeaderName>(name)
            .and_then(|h| h.to_str().ok())
    };
    let mime = field(header::CONTENT_TYPE).unwrap_or("");
    let encoding = field(header::CONTENT_ENCODING).unwrap_or("");
    let language = field(header::CONTENT_LANGUAGE).unwrap_or("");
    let tag = field(header::ETAG).and_then(|tag| {
        let text = tag.trim();
        let (weak, quoted) = text.strip_prefix("W/").map_or((false, text), |s| (true, s));
        Some((weak, serde_json::from_str::<String>(quoted).ok()?))
    });
    let write_tag = |mut out: web::e_tag::Builder<'_>, (weak, value): &(bool, String)| {
        out.set_weak(*weak);
        out.set_value(value);
    };
    let whitelist = web::response::HEADER_WHITELIST.get()?;
    let allowed_headers: Vec<_> = headers
        .iter()
        .filter(|(n, _)| allowed(n.as_str(), whitelist))
        .collect();
    let mut extra = out
        .reborrow()
        .init_additional_headers(allowed_headers.len() as u32);
    for (i, (name, value)) in allowed_headers.into_iter().enumerate() {
        let mut h = extra.reborrow().get(i as u32);
        h.set_name(name.as_str());
        h.set_value(
            value
                .to_str()
                .map_err(|_| error("Invalid response header"))?,
        );
    }
    match status {
        200..=202 => {
            let mut content = out.init_content();
            content.set_status_code(match status {
                201 => SuccessCode::Created,
                202 => SuccessCode::Accepted,
                _ => SuccessCode::Ok,
            });
            content.set_mime_type(mime);
            content.set_encoding(encoding);
            content.set_language(language);
            if let Some(tag) = &tag {
                write_tag(content.reborrow().init_e_tag(), tag);
            }
            if let Some(disposition) = field(header::CONTENT_DISPOSITION) {
                let mut parts = disposition.split(';');
                if parts
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("attachment"))
                {
                    if let Some(name) = parts
                        .filter_map(|p| p.split_once('='))
                        .find(|(k, _)| k.trim().eq_ignore_ascii_case("filename"))
                        .map(|(_, v)| v.trim().trim_matches('"'))
                    {
                        content.reborrow().get_disposition().set_download(name);
                    }
                }
            }
            content.get_body().set_bytes(body);
        }
        204 | 205 => {
            let mut r = out.init_no_content();
            r.set_should_reset_form(status == 205);
            if let Some(tag) = &tag {
                write_tag(r.init_e_tag(), tag);
            }
        }
        304 | 412 => {
            let r = out.init_precondition_failed();
            if let Some(tag) = &tag {
                write_tag(r.init_matching_e_tag(), tag);
            }
        }
        301 | 302 | 303 | 307 | 308 => {
            let mut r = out.init_redirect();
            r.set_switch_to_get(status <= 303);
            r.set_is_permanent(matches!(status, 301 | 308));
            if let Some(location) = field(header::LOCATION) {
                r.set_location(location);
            }
        }
        _ => {
            let html = mime.split(';').next() == Some("text/html");
            let content = if (500..=505).contains(&status) {
                let mut r = out.init_server_error();
                if html {
                    r.set_description_html(String::from_utf8_lossy(body).as_ref());
                    return Ok(());
                }
                if mime.is_empty() && body.is_empty() {
                    return Ok(());
                }
                r.init_non_html_body()
            } else {
                let code = match status {
                    400 => C::BadRequest,
                    403 => C::Forbidden,
                    404 => C::NotFound,
                    405 => C::MethodNotAllowed,
                    406 => C::NotAcceptable,
                    409 => C::Conflict,
                    410 => C::Gone,
                    413 => C::RequestEntityTooLarge,
                    414 => C::RequestUriTooLong,
                    415 => C::UnsupportedMediaType,
                    418 => C::ImATeapot,
                    _ => return Err(error(format!("Unsupported HTTP response status {status}"))),
                };
                let mut r = out.init_client_error();
                r.set_status_code(code);
                if html {
                    r.set_description_html(String::from_utf8_lossy(body).as_ref());
                    return Ok(());
                }
                if mime.is_empty() && body.is_empty() {
                    return Ok(());
                }
                r.init_non_html_body()
            };
            let mut content = content;
            content.set_data(body);
            content.set_encoding(encoding);
            content.set_language(language);
            content.set_mime_type(mime);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn grant_paths_and_queries_are_resolved_separately() {
        let base = "https://example.test/v1/?scope=one%20two";
        assert_eq!(request_url(base, "").unwrap().as_str(), base);
        assert_eq!(
            request_url(base, "child%20item?q=x%26y").unwrap().as_str(),
            "https://example.test/v1/child%20item?scope=one%20two&q=x%26y"
        );
        assert_eq!(
            request_url("https://example.test/v1", "?q=x")
                .unwrap()
                .as_str(),
            "https://example.test/v1?q=x"
        );
        assert!(request_url(base, "child?sc%6Fpe=other").is_err());
        assert!(request_url(base, "../outside").is_err());
        assert_eq!(
            request_url("https://example.test/path//", "child")
                .unwrap()
                .path(),
            "/path//child"
        );
    }

    #[tokio::test]
    async fn bounded_response_checks_length_and_streamed_bytes() {
        fn response(parts: Vec<&'static [u8]>) -> reqwest::Response {
            let chunks = futures::stream::iter(parts.into_iter().map(Ok::<_, std::io::Error>));
            axum::http::Response::new(reqwest::Body::wrap_stream(chunks)).into()
        }
        assert_eq!(
            read_body(response(vec![b"ab", b"c"]), 3).await.unwrap(),
            b"abc"
        );
        assert!(read_body(response(vec![b"abc", b"d"]), 3).await.is_err());
        let known = axum::http::Response::new(reqwest::Body::from("four")).into();
        assert!(read_body(known, 3).await.is_err());
    }

    #[tokio::test]
    async fn expired_oauth_token_is_renewed_once_for_concurrent_requests() {
        use axum::{routing::post, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let exchanges = Arc::new(AtomicUsize::new(0));
        let count = exchanges.clone();
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = calls.clone();
        let app=Router::new().route("/token",post(move || async move {
            let n=count.fetch_add(1,Ordering::SeqCst)+1;
            Json(serde_json::json!({"access_token":format!("token-{n}"),"expires_in":if n==1 {0} else {3600}}))
        })).route("/api",post(move |headers:HeaderMap| async move {
            observed.lock().unwrap().push(headers[header::AUTHORIZATION].to_str().unwrap().to_owned());
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cache = TokenCache::default();
        let call = || async {
            let exchange = exchange_token(
                client.post(format!("{origin}/token")),
                "client",
                "secret",
                "refresh",
            );
            let token = cache.get(exchange).await.unwrap();
            client
                .post(format!("{origin}/api"))
                .bearer_auth(token.as_ref())
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        };
        call().await;
        tokio::join!(call(), call());
        assert_eq!(exchanges.load(Ordering::SeqCst), 2);
        assert_eq!(
            *calls.lock().unwrap(),
            ["Bearer token-1", "Bearer token-2", "Bearer token-2"]
        );
        server.abort();
    }

    #[tokio::test]
    async fn uncacheable_exchanges_reach_waiters_and_cancellation_allows_takeover() {
        use futures::{poll, task::Poll};
        let cache = TokenCache::default();
        for expires_in in [None, Some(0)] {
            let (done, wait) = tokio::sync::oneshot::channel();
            let first = cache.get(async { wait.await.unwrap() });
            let second = cache.get(async { panic!("exchange must be shared") });
            tokio::pin!(first, second);
            assert!(matches!(poll!(&mut first), Poll::Pending));
            assert!(matches!(poll!(&mut second), Poll::Pending));
            done.send(Ok(Token {
                access_token: "shared".into(),
                expires_in,
            }))
            .ok()
            .unwrap();
            let a = first.await.unwrap();
            assert!(Arc::ptr_eq(&a, &second.await.unwrap()));
        }
        let mut canceled = Box::pin(cache.get(std::future::pending()));
        let takeover = cache.get(async {
            Ok(Token {
                access_token: "renewed".into(),
                expires_in: None,
            })
        });
        tokio::pin!(takeover);
        assert!(poll!(&mut canceled).is_pending());
        assert!(poll!(&mut takeover).is_pending());
        drop(canceled);
        assert_eq!(takeover.await.unwrap().as_ref(), "renewed");
        assert!(cache
            .get(async {
                Ok(Token {
                    access_token: "invalid token".into(),
                    expires_in: Some(3600),
                })
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn unauthorized_posts_are_sent_once_and_only_clear_their_own_credential() {
        use axum::{routing::post, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = Arc::new(AtomicUsize::new(0));
        let delayed = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let app = Router::new().route(
            "/{action}",
            post({
                let attempts = attempts.clone();
                let delayed = delayed.clone();
                let resume = resume.clone();
                move |axum::extract::Path(action): axum::extract::Path<String>| {
                    let resume = resume.clone();
                    let delayed = delayed.clone();
                    attempts.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if action == "slow" {
                            delayed.notify_one();
                            resume.notified().await;
                        }
                        if action == "ok" {
                            reqwest::StatusCode::OK
                        } else {
                            reqwest::StatusCode::UNAUTHORIZED
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cache = TokenCache::default();
        let exchanges = std::cell::Cell::new(0);
        let call = |path| {
            cache.dispatch(
                Some(async {
                    exchanges.set(exchanges.get() + 1);
                    // Distinct exchanges may legitimately issue identical token text.
                    Ok(Token {
                        access_token: "same".into(),
                        expires_in: Some(3600),
                    })
                }),
                std::future::ready(Ok(client.post(format!("{origin}/{path}")))),
            )
        };
        let (late, ()) = tokio::join!(call("slow"), async {
            delayed.notified().await;
            assert_eq!(call("deny").await.unwrap().status(), 401);
            assert_eq!(call("ok").await.unwrap().status(), 200);
            resume.notify_one();
        });
        assert_eq!(late.unwrap().status(), 401);
        assert_eq!(call("ok").await.unwrap().status(), 200);
        assert_eq!(exchanges.get(), 2);
        assert_eq!(attempts.load(Ordering::SeqCst), 4);
        server.abort();
    }

    pub(crate) async fn deferred_refresh_checks_policy(
        repo: &Repository,
        block: impl Future<Output = ()>,
    ) {
        use futures::poll;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let transport = SessionTransport::default();
        transport.client(repo, &url).await.unwrap();
        let cache = TokenCache::default();
        let (release, waiting) = tokio::sync::oneshot::channel();
        let request = cache.dispatch(
            Some(async {
                waiting.await.unwrap();
                Ok(Token {
                    access_token: "fixture".into(),
                    expires_in: Some(30),
                })
            }),
            async {
                Ok(transport
                    .client(repo, &url)
                    .await
                    .map_err(error)?
                    .post(url.clone()))
            },
        );
        tokio::pin!(request);
        assert!(poll!(&mut request).is_pending());
        block.await;
        release.send(()).unwrap();
        assert!(request.await.unwrap_err().to_string().contains("blocked"));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }

    #[test]
    fn maps_redirects_and_conditional_responses() {
        let mut message = capnp::message::Builder::new_default();
        let mut out = message.init_root::<web::response::Builder>();
        let mut headers = HeaderMap::new();
        headers.insert(header::LOCATION, "/next".parse().unwrap());
        headers.insert(header::ETAG, "W/\"v1\"".parse().unwrap());
        headers.insert("x-sandstorm-app-version", "1".parse().unwrap());
        write_response(out.reborrow(), 307, &headers, &[]).unwrap();
        let response = out.reborrow_as_reader();
        let web::response::Redirect(redirect) = response.which().unwrap() else {
            panic!("expected redirect")
        };
        assert!(!redirect.get_switch_to_get());
        assert_eq!(redirect.get_location().unwrap(), "/next");
        assert_eq!(response.get_additional_headers().unwrap().len(), 1);
        write_response(out.reborrow(), 304, &headers, &[]).unwrap();
        let web::response::PreconditionFailed(precondition) = out.into_reader().which().unwrap()
        else {
            panic!("expected conditional response")
        };
        let tag = precondition.get_matching_e_tag().unwrap();
        assert!(tag.get_weak());
        assert_eq!(tag.get_value().unwrap(), "v1");
    }
}
