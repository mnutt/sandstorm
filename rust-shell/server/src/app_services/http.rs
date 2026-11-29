//! A persistent outbound ApiSession confined to its selected URL and grant.
use super::{error, Services};
use crate::{
    outbound_http::{pinned_client, Route},
    repository::{HttpAuth, HttpGrant},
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
use std::{rc::Rc, time::Duration};
use tokio::sync::OnceCell;

pub(super) struct HttpSession {
    services: Rc<Services>,
    grant: HttpGrant,
    access_token: OnceCell<String>,
}
impl HttpSession {
    pub(super) fn new(services: Rc<Services>, grant: HttpGrant) -> Self {
        Self {
            services,
            grant,
            access_token: OnceCell::new(),
        }
    }
    async fn authorize(&self) -> capnp::Result<()> {
        self.services.authorize().await?;
        self.services
            .repo
            .check_powerbox_grant(&self.grant.template)
            .await
            .map_err(error)
    }

    async fn refresh(&self, base: &Url, refresh: &str) -> capnp::Result<String> {
        let (provider, endpoint) = match base.origin().ascii_serialization().as_str() {
            "https://api.github.com" => ("github", "https://github.com/login/oauth/access_token"),
            "https://apidata.googleusercontent.com" | "https://www.googleapis.com" => {
                ("google", "https://www.googleapis.com/oauth2/v4/token")
            }
            _ => return Err(error("Unsupported OAuth service for this URL")),
        };
        let (id, secret) = self
            .services
            .repo
            .http_oauth_client(provider)
            .await
            .map_err(error)?;
        let endpoint = Url::parse(endpoint).map_err(error)?;
        let client = pinned_client(&self.services.repo, &endpoint, Route::Server)
            .await
            .map_err(error)?;
        self.authorize().await?;
        #[derive(serde::Deserialize)]
        struct Token {
            access_token: String,
        }
        let response = client
            .post(endpoint)
            .timeout(Duration::from_secs(30))
            .header(header::ACCEPT, "application/json")
            .form(&[
                ("client_id", id.as_str()),
                ("client_secret", secret.as_str()),
                ("refresh_token", refresh),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|_| error("OAuth refresh failed"))?;
        if !response.status().is_success() {
            return Err(error("OAuth refresh failed"));
        }
        let token = response
            .json::<Token>()
            .await
            .map_err(|_| error("Invalid OAuth response"))?;
        if token.access_token.is_empty() {
            return Err(error("Invalid OAuth response"));
        }
        Ok(token.access_token)
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        context: web::context::Reader<'_>,
        body: Option<(&str, &[u8])>,
        out: web::response::Builder<'_>,
    ) -> capnp::Result<()> {
        self.authorize().await?;
        let url = request_url(&self.grant.url, path)?;
        let client = pinned_client(&self.services.repo, &url, Route::AppSession)
            .await
            .map_err(error)?;
        let mut request = client
            .request(method, url.clone())
            .header(header::USER_AGENT, "sandstorm app")
            .headers(headers(context)?);
        request = match &self.grant.authorization {
            HttpAuth::None => request,
            HttpAuth::Basic(user, password) => request.basic_auth(user, Some(password)),
            HttpAuth::Bearer(value) => request.bearer_auth(value),
            HttpAuth::Refresh(refresh) => request.bearer_auth(
                self.access_token
                    .get_or_try_init(|| self.refresh(&url, refresh))
                    .await?,
            ),
        };
        if let Some((mime, bytes)) = body {
            if !mime.is_empty() {
                request = request.header(header::CONTENT_TYPE, mime);
            }
            request = request.body(bytes.to_vec());
        }
        self.authorize().await?;
        let response = request
            .send()
            .await
            .map_err(|_| error("Outbound HTTP request failed"))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response
            .bytes()
            .await
            .map_err(|_| error("Incomplete HTTP response"))?;
        self.authorize().await?;
        write_response(out, status, &headers, &bytes)
    }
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
    let url =
        Url::parse(&format!("{base}/{path}")).map_err(|_| error("Invalid HTTP request path"))?;
    let prefix = original.path().trim_end_matches('/');
    if url.origin() != original.origin()
        || !(url.path() == original.path()
            || url
                .path()
                .strip_prefix(prefix)
                .is_some_and(|p| p.starts_with('/')))
    {
        return Err(error("Request path leaves the granted URL"));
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
        self.services.authorize().await?;
        let p = params.get()?;
        if !p.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let secret = self
            .services
            .repo
            .save_powerbox_grant(self.grant.template.clone(), p.get_seal_for()?)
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
            Method::GET,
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
        self.request(
            Method::POST,
            p.get_path()?.to_str()?,
            p.get_context()?,
            Some((
                p.get_content()?.get_mime_type()?.to_str()?,
                p.get_content()?.get_content()?,
            )),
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
        self.request(
            Method::PUT,
            p.get_path()?.to_str()?,
            p.get_context()?,
            Some((
                p.get_content()?.get_mime_type()?.to_str()?,
                p.get_content()?.get_content()?,
            )),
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
mod tests {
    use super::*;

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
