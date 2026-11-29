pub(crate) mod descriptor;
use crate::{
    grain::Lease,
    shell_capnp::{self as api, powerbox_request, powerbox_selection},
};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::{cell::Cell, collections::HashMap, future::Future, rc::Rc};

struct HostedProvider {
    key: String,
    session: String,
    attached: tokio::sync::OnceCell<()>,
}

pub(crate) struct Request {
    grain: Rc<Lease>,
    path: Vec<String>,
    descriptors: Vec<String>,
    requesters: Vec<String>,
    hosted: HashMap<String, String>,
    provider: Rc<tokio::sync::Mutex<Option<Rc<HostedProvider>>>>,
    selection_reserved: Cell<bool>,
    expires: tokio::time::Instant,
    canceled: Cell<bool>,
    cleaned: tokio::sync::OnceCell<()>,
}
pub(crate) fn nonce() -> capnp::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| capnp::Error::failed("Cannot create request".into()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn query(input: capnp::text_list::Reader<'_>) -> capnp::Result<Vec<String>> {
    let result: Vec<String> = input
        .iter()
        .map(|s| Ok(s?.to_str()?.to_owned()))
        .collect::<capnp::Result<_>>()?;
    Ok(result)
}
impl Request {
    pub(crate) async fn open(
        grain: Rc<Lease>,
        mut path: Vec<String>,
        requesters: Vec<String>,
        expires: tokio::time::Instant,
        query: Vec<String>,
    ) -> Result<(Self, Value), crate::application_error::Error> {
        path.push(nonce().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot create request".into(),
            )
        })?);
        let mut request = Self {
            grain,
            path,
            descriptors: query,
            expires,
            requesters,
            hosted: Default::default(),
            provider: Default::default(),
            selection_reserved: Cell::new(false),
            canceled: Cell::new(false),
            cleaned: Default::default(),
        };
        let mut input = json!({"query":request.descriptors});
        let session = request.grain.session();
        let mut cards = if let Some(repo) = &session.repository {
            let matches = repo
                .powerbox_grains(&session.token, &request.descriptors)
                .await?;
            input["grainMatches"] = json!(matches);
            matches.cards
        } else {
            Default::default()
        };
        let mut value = request.call("begin", input).await?;
        if let Some(candidates) = value["candidates"].as_array_mut() {
            for candidate in candidates {
                if let Some(id) = candidate.get("matchedGrain").and_then(Value::as_str) {
                    let card = cards
                        .remove(id)
                        .ok_or((StatusCode::BAD_GATEWAY, "Unknown provider candidate".into()))?;
                    if candidate["hostedObject"] == true {
                        request
                            .hosted
                            .insert(text(candidate, "key").to_owned(), id.to_owned());
                    }
                    for field in ["title", "iconSrc", "roles"] {
                        candidate[field] = card[field].clone();
                    }
                }
            }
        }
        Ok((request, value))
    }
    async fn select(
        self: &Rc<Self>,
        data: Value,
    ) -> Result<Value, crate::application_error::Error> {
        self.check_live()?;
        if self.selection_reserved.replace(true) {
            return Err((
                StatusCode::CONFLICT,
                "This request already has a selection.".into(),
            ));
        }
        if data["mode"] == "hosted" && self.grain.session().repository.is_some() {
            let key = text(&data, "key");
            let grain_id = self
                .hosted
                .get(key)
                .ok_or((StatusCode::BAD_REQUEST, "Unknown hosted provider.".into()))?;
            let request = self.clone();
            let key = key.to_owned();
            let grain_id = grain_id.clone();
            // Finish issuance even if the caller drops the RPC during the Mongo commit.
            // The request then owns the lease, or closes it if cancellation won.
            return tokio::task::spawn_local(
                async move { request.open_hosted(key, grain_id).await },
            )
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Provider opening stopped.".into(),
                )
            })?;
        }
        let selected = self.call("select", data).await?;
        if matches!(text(&selected, "status"), "waiting" | "oauth" | "email") {
            self.selection_reserved.set(false);
        }
        Ok(selected)
    }

    async fn open_hosted(
        &self,
        key: String,
        grain_id: String,
    ) -> Result<Value, crate::application_error::Error> {
        let mut provider = self.provider.lock().await;
        self.check_live()?;
        let session = self.grain.session();
        let repo = session
            .repository
            .as_ref()
            .expect("native provider repository");
        let requester = self.requesters.last().expect("requester lease");
        let view = repo
            .issue_provider_session(
                &session.token,
                &grain_id,
                &session.origin,
                &self.requesters,
                &self.descriptors,
            )
            .await?;
        *provider = Some(Rc::new(HostedProvider {
            key,
            session: view.lease.clone(),
            attached: Default::default(),
        }));
        if let Err(closed) = self.check_live() {
            repo.close_provider(requester, &view.lease).await?;
            return Err(closed);
        }
        Ok(json!({"status":"provider","origin":view.origin,"title":view.title,"url":view.url}))
    }

    async fn poll_hosted(&self) -> Result<Value, crate::application_error::Error> {
        let session = self.grain.session();
        let Some(repo) = &session.repository else {
            return self.call("poll", json!({})).await;
        };
        let provider = self
            .provider
            .lock()
            .await
            .clone()
            .ok_or((StatusCode::CONFLICT, "No provider is open".into()))?;
        if self.canceled.get() || tokio::time::Instant::now() >= self.expires {
            return Err((StatusCode::CONFLICT, "Connection request closed".into()));
        }
        Ok(
            match repo
                .poll_provider(&session.token, &self.requesters, &provider.session)
                .await?
            {
                Some((token, descriptor)) => {
                    json!({"status":"complete","token":token,"descriptor":descriptor})
                }
                None => json!({"status":"waiting"}),
            },
        )
    }

    // Own the cleanup inputs so Drop can finish the same operation after the
    // request capability (or a pending cancellation RPC) is released.
    fn cleanup(
        &self,
    ) -> impl Future<Output = Result<(), crate::application_error::Error>> + 'static {
        let grain = self.grain.clone();
        let path = self.path.clone();
        let provider = self.provider.clone();
        let requester = self.requesters.last().expect("requester lease").clone();
        async move {
            // Wait for any in-flight issuance before acknowledging cancellation.
            let lease = provider.lock().await.clone();
            if let (Some(repo), Some(lease)) = (&grain.session().repository, lease) {
                repo.close_provider(&requester, &lease.session).await?;
            }
            bridge_call(&grain, &path, "cancel", json!({})).await?;
            Ok(())
        }
    }

    async fn call(
        &self,
        operation: &str,
        data: Value,
    ) -> Result<Value, crate::application_error::Error> {
        self.check_live()?;
        bridge_call(&self.grain, &self.path, operation, data).await
    }

    fn check_live(&self) -> Result<(), crate::application_error::Error> {
        if self.canceled.get() || tokio::time::Instant::now() >= self.expires {
            return Err((StatusCode::CONFLICT, "Connection request closed".into()));
        }
        Ok(())
    }
}

async fn bridge_call(
    grain: &Lease,
    path: &[String],
    operation: &str,
    mut data: Value,
) -> Result<Value, crate::application_error::Error> {
    let mut operation = operation.to_owned();
    for id in path.iter().skip(1).rev() {
        data = json!({"mode":"nested","nestedRequest":id,"nestedOperation":operation,"nestedInput":data});
        operation = "select".to_owned();
    }
    data["request"] = json!(path[0]);
    data["operation"] = json!(operation);
    let mut value = grain.bridge_call("powerbox", data).await?;
    for _ in path.iter().skip(1) {
        value = value["view"].take();
    }
    Ok(value)
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
pub(crate) fn write(v: &Value, mut out: api::powerbox_state::Builder<'_>) -> capnp::Result<()> {
    match text(v, "status") {
        "choices" => {
            let mut choices = out.init_choices();
            choices.set_limited(v["limited"].as_bool().unwrap_or(false));
            choices.set_legacy(v["legacy"].as_bool().unwrap_or(false));
            let rows = v["candidates"]
                .as_array()
                .ok_or_else(|| capnp::Error::failed("Invalid candidates".into()))?;
            let mut list = choices.init_candidates(rows.len() as u32);
            for (i, row) in rows.iter().enumerate() {
                let mut item = list.reborrow().get(i as u32);
                item.set_key(text(row, "key"));
                item.set_title(text(row, "title"));
                item.set_detail(text(row, "detail"));
                item.set_icon_src(text(row, "iconSrc"));
                item.set_disabled_reason(text(row, "disabledReason"));
                item.set_identity(row["identity"].as_bool().unwrap_or(false));
                item.set_ui_view(row["uiView"].as_bool().unwrap_or(false));
                item.set_hosted_object(row["hostedObject"].as_bool().unwrap_or(false));
                item.set_url_input(row["urlInput"].as_bool().unwrap_or(false));
                item.set_email_input(row["emailInput"].as_bool().unwrap_or(false));
                item.set_oauth_provider(match row["oauthProvider"].as_str() {
                    Some("github") => api::HttpOAuthProvider::Github,
                    Some("google") => api::HttpOAuthProvider::Google,
                    _ => api::HttpOAuthProvider::None,
                });
                if let Some(roles) = row["roles"].as_array() {
                    let mut list = item.init_roles(roles.len() as u32);
                    for (j, role) in roles.iter().enumerate() {
                        let mut item = list.reborrow().get(j as u32);
                        item.set_key(text(role, "key"));
                        item.set_title(text(role, "title"));
                    }
                }
            }
        }
        "provider" => {
            let mut item = out.init_provider();
            item.set_title(text(v, "title"));
            item.set_url(text(v, "url"));
            item.set_origin(text(v, "origin"));
        }
        "oauth" => {
            let mut item = out.init_oauth();
            item.set_request(text(v, "request"));
            item.set_url(text(v, "url"));
        }
        "email" => out.set_email(text(v, "address")),
        "complete" => {
            let mut item = out.init_complete();
            item.set_token(text(v, "token"));
            item.set_descriptor(text(v, "descriptor"));
        }
        "waiting" => out.set_waiting(()),
        "" => out.set_closed(()),
        _ => return Err(capnp::Error::failed("Unsupported Powerbox state".into())),
    }
    Ok(())
}
impl powerbox_request::Server for Request {
    async fn select(
        self: Rc<Self>,
        params: powerbox_request::SelectParams,
        mut results: powerbox_request::SelectResults,
    ) -> capnp::Result<()> {
        let selection = params.get()?.get_selection()?;
        let key = selection.get_key()?.to_str()?;
        use powerbox_selection::Which;
        let (mode, field, value) = match selection.which()? {
            Which::Direct(()) => ("direct", "key", key),
            Which::Identity(v) => ("identity", "role", v?.to_str()?),
            Which::View(v) => ("view", "role", v?.to_str()?),
            Which::Hosted(()) => ("hosted", "key", key),
            Which::Webkey(v) => ("webkey", "url", v?.to_str()?),
            Which::Url(v) => ("url", "url", v?.to_str()?),
            Which::SendEmail(v) => ("sendEmail", "email", v?.to_str()?),
            Which::VerifyEmail(v) => ("verifyEmail", "code", v?.to_str()?),
            Which::StartOAuth(()) => ("oauthStart", "key", key),
            Which::FinishOAuth(()) => ("oauthFinish", "key", key),
        };
        let mut data = json!({"key":key,"mode":mode});
        data[field] = json!(value);
        match Request::select(&self, data).await {
            Ok(value) => write(&value, results.get().init_result().init_value()),
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn poll(
        self: Rc<Self>,
        _: powerbox_request::PollParams,
        mut results: powerbox_request::PollResults,
    ) -> capnp::Result<()> {
        match self.poll_hosted().await {
            Ok(value) => write(&value, results.get().init_result().init_value()),
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn cancel(
        self: Rc<Self>,
        _: powerbox_request::CancelParams,
        _: powerbox_request::CancelResults,
    ) -> capnp::Result<()> {
        self.canceled.set(true);
        self.cleaned
            .get_or_try_init(|| self.cleanup())
            .await
            .map_err(|(_, message)| capnp::Error::failed(message))?;
        Ok(())
    }
    async fn nested(
        self: Rc<Self>,
        params: powerbox_request::NestedParams,
        mut results: powerbox_request::NestedResults,
    ) -> capnp::Result<()> {
        if self.canceled.get() || tokio::time::Instant::now() >= self.expires {
            return crate::workflow::failure(
                (StatusCode::CONFLICT, "Connection request closed".into()),
                results.get().init_result().init_failure(),
            );
        }
        let mut requesters = self.requesters.clone();
        let provider = self.provider.lock().await.clone();
        if let Some(provider) = provider {
            // A nested service chooser needs a registry context for its requesting
            // provider. Ordinary hosted selection and polling never attach one.
            let attached = provider.attached.get_or_try_init(|| async {
                let state = self.call("select", json!({"mode":"attachHosted","key":provider.key,"sessionId":provider.session})).await?;
                if state["status"] != "attached" {
                    return Err((StatusCode::BAD_GATEWAY,"Provider session was not attached".into()));
                }
                Ok(())
            }).await;
            if let Err(error) = attached {
                return crate::workflow::failure(error, results.get().init_result().init_failure());
            }
            requesters.push(provider.session.clone());
        } else if self.grain.session().repository.is_some() {
            return crate::workflow::failure(
                (StatusCode::CONFLICT, "No provider is open".into()),
                results.get().init_result().init_failure(),
            );
        }
        let opened = Self::open(
            self.grain.clone(),
            self.path.clone(),
            requesters,
            self.expires,
            query(params.get()?.get_query()?)?,
        )
        .await;
        match opened {
            Ok((child, value)) => {
                write(&value, results.get().init_result().init_value())?;
                results.get().set_request(capnp_rpc::new_client(child));
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())?
            }
        }
        Ok(())
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        if !self.cleaned.initialized() {
            let cleanup = self.cleanup();
            tokio::task::spawn_local(async move {
                let _ = cleanup.await;
            });
        }
    }
}
