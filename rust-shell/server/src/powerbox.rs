pub(crate) mod descriptor;
use crate::{
    grain::Lease,
    shell_capnp::{self as api, powerbox_request, powerbox_selection},
};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    rc::{Rc, Weak},
};
use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct RequestSlot(RefCell<Option<(Weak<Cell<bool>>, Instant)>>);
impl RequestSlot {
    fn reserve(
        &self,
        canceled: &Rc<Cell<bool>>,
        expires: Instant,
    ) -> Result<(), crate::application_error::Error> {
        let mut slot = self.0.borrow_mut();
        if slot.as_ref().is_some_and(|(previous, until)| {
            *until > Instant::now() && previous.upgrade().is_some_and(|c| !c.get())
        }) {
            return Err((
                StatusCode::CONFLICT,
                "A Powerbox request is already open.".into(),
            ));
        }
        *slot = Some((Rc::downgrade(canceled), expires));
        Ok(())
    }
}
enum GrantChoice {
    Candidate {
        target: String,
        role: String,
    },
    Webkey(String),
    Service(crate::repository::ServiceChoice, String),
    Email {
        query: crate::repository::EmailQuery,
        address: String,
        code: Option<String>,
    },
}
struct EmailChallenge {
    address: String,
    nonce: String,
    digest: String,
}
struct PendingOAuth {
    key: String,
    service: crate::oauth::Service,
    binding: String,
    request: String,
}
impl Drop for PendingOAuth {
    fn drop(&mut self) {
        self.service.cancel(&self.binding, &self.request);
    }
}
struct HostedProvider {
    grain_id: String,
    session: String,
    attached: tokio::sync::OnceCell<()>,
}

pub(crate) struct Request {
    grain: Rc<Lease>,
    path: Vec<String>,
    descriptors: Vec<String>,
    requesters: Vec<String>,
    services: HashMap<String, crate::repository::ServiceChoice>,
    hosted: HashMap<String, String>,
    provider: Rc<tokio::sync::Mutex<Option<Rc<HostedProvider>>>>,
    pending_grant: Rc<tokio::sync::Mutex<Option<String>>>,
    selection_reserved: Cell<bool>,
    expires: tokio::time::Instant,
    canceled: Rc<Cell<bool>>,
    email_query: Option<crate::repository::EmailQuery>,
    email_addresses: HashMap<String, String>,
    can_add_email: bool,
    sent_email: RefCell<Option<EmailChallenge>>,
    views: HashMap<String, String>,
    parent: Option<Weak<Request>>,
    child: RequestSlot,
    http: HashMap<String, crate::repository::HttpChoice>,
    oauth: RefCell<Option<PendingOAuth>>,
    registry_query: Vec<String>,
    registry: tokio::sync::OnceCell<Value>,
    registry_started: Cell<bool>,
    cleaned: tokio::sync::OnceCell<()>,
}
fn match_registry(
    descriptors: &[String],
    state: &mut Value,
) -> Result<(), crate::application_error::Error> {
    use crate::sandstorm_capnp::powerbox_capnp::powerbox_descriptor::MatchQuality;
    use std::collections::{BTreeMap, BTreeSet};
    let invalid = || {
        (
            StatusCode::BAD_GATEWAY,
            "Invalid service registry response.".into(),
        )
    };
    let clauses = descriptors
        .iter()
        .map(|d| descriptor::query_clause(d).map_err(|_| invalid()))
        .collect::<Result<Vec<_>, _>>()?;
    let rows = state["candidates"].as_array_mut().ok_or_else(invalid)?;
    // A service must have the same registry ID for every tag of a matching clause.
    let mut matches: BTreeMap<(String, usize), (BTreeSet<usize>, Value)> = BTreeMap::new();
    for mut row in std::mem::take(rows) {
        let m = row
            .as_object_mut()
            .and_then(|r| r.remove("match"))
            .ok_or_else(invalid)?;
        let id = m["id"].as_str().ok_or_else(invalid)?;
        let clause = m["clause"].as_u64().ok_or_else(invalid)? as usize;
        let tag = m["tag"].as_u64().ok_or_else(invalid)? as usize;
        if clauses.get(clause).is_none_or(|c| tag >= c.tags.len()) {
            return Err(invalid());
        }
        matches
            .entry((id.into(), clause))
            .or_insert_with(|| (BTreeSet::new(), row))
            .0
            .insert(tag);
    }
    let mut accepted = BTreeMap::new();
    let mut excluded = BTreeSet::new();
    for ((id, i), (tags, row)) in matches {
        if tags.len() != clauses[i].tags.len() {
            continue;
        }
        match clauses[i].quality {
            MatchQuality::Unacceptable => {
                excluded.insert(id);
            }
            MatchQuality::Preferred => {
                accepted.insert(id, row);
            }
            MatchQuality::Acceptable => {
                accepted.entry(id).or_insert(row);
            }
        }
    }
    rows.extend(
        accepted
            .into_iter()
            .filter_map(|(id, row)| (!excluded.contains(&id)).then_some(row)),
    );
    Ok(())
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
        parent: Option<Rc<Request>>,
        requesters: Vec<String>,
        expires: tokio::time::Instant,
        query: Vec<String>,
    ) -> Result<(Self, Value), crate::application_error::Error> {
        let mut path = parent.as_ref().map(|p| p.path.clone()).unwrap_or_default();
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
            services: Default::default(),
            hosted: Default::default(),
            provider: Default::default(),
            pending_grant: Default::default(),
            selection_reserved: Cell::new(false),
            canceled: Default::default(),
            email_query: None,
            email_addresses: Default::default(),
            can_add_email: false,
            sent_email: Default::default(),
            views: Default::default(),
            parent: parent.as_ref().map(Rc::downgrade),
            child: Default::default(),
            http: Default::default(),
            oauth: Default::default(),
            registry_query: Vec::new(),
            registry: Default::default(),
            registry_started: Default::default(),
            cleaned: Default::default(),
        };
        let slot = parent
            .as_ref()
            .map_or(&request.grain.powerbox_slot, |p| &p.child);
        slot.reserve(&request.canceled, expires)?;
        request.check_live()?;
        let session = request.grain.session();
        let Some(repo) = &session.repository else {
            request.registry_query = request.descriptors.clone();
            let state = request.registry_state().await?.clone();
            return Ok((request, state));
        };
        let matches = repo
            .powerbox_grains(&session.token, &request.requesters, &request.descriptors)
            .await?;
        request.registry_query = matches.registry_query;
        let mut state = if request.registry_query.is_empty() {
            json!({"status":"choices","candidates":[]})
        } else {
            request.registry_state().await?.clone()
        };
        let rows = state["candidates"]
            .as_array_mut()
            .ok_or((StatusCode::BAD_GATEWAY, "Invalid Powerbox choices".into()))?;
        for (i, (choice, mut card)) in matches.services.into_iter().enumerate() {
            let key = format!("service-{i}");
            card["key"] = json!(key);
            rows.push(card);
            request.services.insert(key, choice);
        }
        for (i, (choice, mut card)) in matches.http.into_iter().enumerate() {
            let key = format!("http-{i}");
            card["key"] = json!(key);
            rows.push(card);
            request.http.insert(key, choice);
        }
        if let Some((query, choices)) = matches.email {
            request.email_query = Some(query);
            for (i, address) in choices.addresses.into_iter().enumerate() {
                let key = format!("email-{i}");
                rows.push(json!({"key":key,"title":address}));
                request.email_addresses.insert(key, address);
            }
            if choices.add {
                request.can_add_email = choices.enabled;
                rows.push(json!({"key":"email-new","title":"Verify a new email address","emailInput":true,"disabledReason":if choices.enabled {""} else {"An administrator must enable email sign-in before email verification can be used."}}));
            }
        }
        for (index, (id, mut card)) in matches.cards.into_iter().enumerate() {
            let key = format!("grain-{index}");
            if card["uiView"] == true {
                request.views.insert(key.clone(), id.clone());
            }
            if card["hostedObject"] == true {
                request.hosted.insert(key.clone(), id);
            }
            card["key"] = json!(key);
            rows.push(card);
        }
        request.check_live()?;
        Ok((request, state))
    }

    async fn registry_state(&self) -> Result<&Value, crate::application_error::Error> {
        self.registry.get_or_try_init(|| async {
            if let Some(parent) = &self.parent {
                let parent = parent.upgrade().ok_or_else(closed)?;
                Box::pin(parent.registry_state()).await?;
                let provider = parent.provider.lock().await.clone();
                if let Some(provider) = provider {
                    provider.attached.get_or_try_init(|| async {
                        let state = parent.call("select", json!({"mode":"attachHosted","grainId":provider.grain_id,"sessionId":provider.session})).await?;
                        if state["status"] != "attached" { return Err((StatusCode::BAD_GATEWAY,"Provider session was not attached".into())); }
                        Ok(())
                    }).await?;
                }
            }
            self.check_live()?;
            self.registry_started.set(true);
            let native=self.grain.session().repository.is_some();
            let mut state=self.call("begin", json!({"query":self.registry_query,"servicesOnly":native})).await?;
            if native { match_registry(&self.registry_query,&mut state)?; }
            Ok(state)
        }).await
    }

    async fn select(
        self: &Rc<Self>,
        data: Value,
    ) -> Result<Value, crate::application_error::Error> {
        self.check_live()?;
        if self
            .oauth
            .borrow()
            .as_ref()
            .is_some_and(|p| data["mode"] != "oauthFinish" || text(&data, "key") != p.key)
        {
            return Err((
                StatusCode::CONFLICT,
                "Finish or cancel the current authorization.".into(),
            ));
        }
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
            let grain_id = grain_id.clone();
            // Finish issuance even if the caller drops the RPC during the Mongo commit.
            // The request then owns the lease, or closes it if cancellation won.
            return tokio::task::spawn_local(async move { request.open_hosted(grain_id).await })
                .await
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Provider opening stopped.".into(),
                    )
                })?;
        }
        let key = text(&data, "key");
        let mode = text(&data, "mode");
        let session = self.grain.session();
        let native_choice = match (mode, &session.repository) {
            (_, Some(repo)) if self.http.contains_key(key) => {
                use crate::repository::{HttpChoice, ServiceChoice};
                let (url, credential) = match (&self.http[key], mode) {
                    (HttpChoice::Custom, "url") => (text(&data, "url"), None),
                    (HttpChoice::Direct(url), "direct") => (url.as_str(), None),
                    (
                        HttpChoice::OAuth {
                            provider, scopes, ..
                        },
                        "oauthStart",
                    ) => {
                        let service = match provider {
                            crate::oauth::Provider::Github => &session.github,
                            crate::oauth::Provider::Google => &session.google,
                            _ => unreachable!(),
                        };
                        let binding = format!(
                            "powerbox:{}",
                            self.path.last().expect("Powerbox request ID")
                        );
                        let started = service.start_http(repo, &binding, scopes).await?;
                        let pending = PendingOAuth {
                            key: key.into(),
                            service: service.clone(),
                            binding,
                            request: started.request.clone(),
                        };
                        self.check_live()?;
                        self.oauth.replace(Some(pending));
                        self.selection_reserved.set(false);
                        return Ok(
                            json!({"status":"oauth","request":started.request,"url":started.url}),
                        );
                    }
                    (HttpChoice::OAuth { url, .. }, "oauthFinish") => {
                        let pending = self.oauth.take().ok_or((
                            StatusCode::BAD_REQUEST,
                            "Start authorization first.".into(),
                        ))?;
                        let credential = pending
                            .service
                            .finish_http(repo, &pending.binding, &pending.request)
                            .await?;
                        self.check_live()?;
                        let Some(credential) = credential else {
                            self.oauth.replace(Some(pending));
                            self.selection_reserved.set(false);
                            return Ok(json!({"status":"waiting"}));
                        };
                        (url.as_str(), Some(credential))
                    }
                    _ => {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "Invalid HTTP service selection.".into(),
                        ))
                    }
                };
                Some(GrantChoice::Service(
                    ServiceChoice::Http {
                        url: url.into(),
                        credential,
                    },
                    String::new(),
                ))
            }
            ("identity" | "direct", _) if self.services.contains_key(key) => {
                let choice = self.services[key].clone();
                if matches!(choice, crate::repository::ServiceChoice::Identity { .. })
                    != (mode == "identity")
                {
                    return Err((StatusCode::BAD_REQUEST, "Invalid service selection.".into()));
                }
                Some(GrantChoice::Service(choice, text(&data, "role").into()))
            }
            ("view", Some(_)) => Some(GrantChoice::Candidate {
                target: self
                    .views
                    .get(key)
                    .ok_or((StatusCode::BAD_REQUEST, "Unknown grain view.".into()))?
                    .clone(),
                role: text(&data, "role").into(),
            }),
            ("webkey", Some(_)) => Some(GrantChoice::Webkey(text(&data, "url").into())),
            ("direct", _) if self.email_addresses.contains_key(key) => Some(GrantChoice::Email {
                query: self.email_query.clone().expect("native email query"),
                address: self.email_addresses[key].clone(),
                code: None,
            }),
            ("sendEmail", Some(repo)) if key == "email-new" && self.can_add_email => {
                let address = text(&data, "email");
                if self.sent_email.borrow().is_some() || !crate::mail::valid_email(address) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Invalid email verification request.".into(),
                    ));
                }
                let code = crate::mail::code()?;
                // Only this request can turn the emailed code into a redeemable credential token.
                let nonce = nonce().map_err(|_| {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Cannot create verification request.".into(),
                    )
                })?;
                let bound_code = format!("{nonce}:{code}");
                let issued = repo
                    .prepare_powerbox_email(
                        &session.token,
                        &self.requesters,
                        self.email_query.as_ref().expect("native email query"),
                        address,
                        &bound_code,
                    )
                    .await?;
                let digest = issued.digest.clone();
                crate::mail::send_powerbox_code(repo, issued, address, &code, &session.origin)
                    .await?;
                self.check_live()?;
                self.sent_email.replace(Some(EmailChallenge {
                    address: address.into(),
                    nonce,
                    digest,
                }));
                self.selection_reserved.set(false);
                return Ok(json!({"status":"email","address":address}));
            }
            ("verifyEmail", _) if key == "email-new" && self.can_add_email => {
                let sent = self.sent_email.borrow();
                let challenge = sent.as_ref().ok_or((
                    StatusCode::BAD_REQUEST,
                    "Send a verification code first.".into(),
                ))?;
                let code = text(&data, "code").trim();
                let bound_code = format!("{}:{code}", challenge.nonce);
                if crate::repository::hash(&bound_code) != challenge.digest {
                    self.selection_reserved.set(false);
                    return Err((StatusCode::BAD_REQUEST, "Invalid verification code.".into()));
                }
                Some(GrantChoice::Email {
                    query: self.email_query.clone().expect("native email query"),
                    address: challenge.address.clone(),
                    code: Some(bound_code),
                })
            }
            _ => None,
        };
        if let Some(choice) = native_choice {
            let request = self.clone();
            return tokio::task::spawn_local(async move { request.issue_grant(choice).await })
                .await
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Capability selection stopped.".into(),
                    )
                })?;
        }
        if session.repository.is_some() && self.registry_query.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "Unknown Powerbox option.".into()));
        }
        let state = self.registry_state().await?;
        if session.repository.is_some()
            && !state["candidates"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| text(row, "key") == key))
        {
            return Err((StatusCode::BAD_REQUEST, "Unknown Powerbox option.".into()));
        }
        let selected = self.call("select", data).await?;
        if matches!(text(&selected, "status"), "waiting" | "oauth" | "email") {
            self.selection_reserved.set(false);
        }
        Ok(selected)
    }

    async fn issue_grant(
        &self,
        choice: GrantChoice,
    ) -> Result<Value, crate::application_error::Error> {
        let mut pending = self.pending_grant.lock().await;
        self.check_live()?;
        let session = self.grain.session();
        let repo = session
            .repository
            .as_ref()
            .expect("native grant repository");
        let token = crate::repository::new_sturdy_ref().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot create grant".into(),
            )
        })?;
        *pending = Some(token.clone());
        let descriptor = match choice {
            GrantChoice::Service(choice, role) => {
                repo.issue_service(&session.token, &self.requesters, &choice, &role, &token)
                    .await?
            }
            GrantChoice::Candidate { target, role } => {
                repo.issue_powerbox_view(&session.token, &self.requesters, &target, &role, &token)
                    .await?
            }
            GrantChoice::Email {
                query,
                address,
                code,
            } => {
                repo.issue_email_proof(
                    &session.token,
                    &self.requesters,
                    &query,
                    &address,
                    code.as_deref(),
                    &token,
                )
                .await?
            }
            GrantChoice::Webkey(link) => {
                repo.redeem_powerbox_webkey(&session.token, &self.requesters, &link, &token)
                    .await?;
                String::new()
            }
        };
        self.check_live()?;
        Ok(json!({"status":"complete","token":token,"descriptor":descriptor}))
    }

    async fn open_hosted(
        &self,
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
            grain_id,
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
        self.check_live()?;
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
        self.oauth.take();
        let grain = self.grain.clone();
        let path = self.path.clone();
        let registry_started = self.registry_started.get();
        let provider = self.provider.clone();
        let pending_grant = self.pending_grant.clone();
        let requester = self.requesters.last().expect("requester lease").clone();
        async move {
            // Wait for any in-flight issuance before acknowledging cancellation.
            if let Some(repo) = &grain.session().repository {
                let mut pending = pending_grant.lock().await;
                if let Some(token) = pending.as_ref() {
                    repo.discard_powerbox_grant(&requester, token).await?;
                    *pending = None;
                }
            }
            let lease = provider.lock().await.clone();
            if let (Some(repo), Some(lease)) = (&grain.session().repository, lease) {
                repo.close_provider(&requester, &lease.session).await?;
            }
            if registry_started {
                bridge_call(&grain, &path, "cancel", json!({})).await?;
            }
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
        if self.canceled.get() || Instant::now() >= self.expires {
            return Err(closed());
        }
        let mut ancestor = self.parent.clone();
        while let Some(weak) = ancestor {
            let request = weak.upgrade().ok_or_else(closed)?;
            if request.canceled.get() {
                return Err(closed());
            }
            ancestor = request.parent.clone();
        }
        Ok(())
    }
}

fn closed() -> crate::application_error::Error {
    (StatusCode::CONFLICT, "Connection request closed".into())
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
            Ok(value)
                if value["status"] == "complete"
                    && (matches!(mode, "view" | "webkey")
                        || self.services.contains_key(key)
                        || self.http.contains_key(key)
                        || self.email_addresses.contains_key(key)
                        || key == "email-new")
                    && self.grain.session().repository.is_some() =>
            {
                let mut pending = self.pending_grant.lock().await;
                if let Err(error) = self.check_live() {
                    return crate::workflow::failure(
                        error,
                        results.get().init_result().init_failure(),
                    );
                }
                write(&value, results.get().init_result().init_value())?;
                *pending = None;
                Ok(())
            }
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
            requesters.push(provider.session.clone());
        } else if self.grain.session().repository.is_some() {
            return crate::workflow::failure(
                (StatusCode::CONFLICT, "No provider is open".into()),
                results.get().init_result().init_failure(),
            );
        }
        let opened = Self::open(
            self.grain.clone(),
            Some(self.clone()),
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

#[cfg(test)]
mod registry_tests {
    use super::*;
    use crate::sandstorm_capnp::powerbox_capnp::powerbox_descriptor::{self, MatchQuality};
    use base64::{engine::general_purpose::STANDARD, Engine};

    fn clause(ids: &[u64], quality: MatchQuality) -> String {
        let mut message = capnp::message::Builder::new_default();
        let mut root = message.init_root::<powerbox_descriptor::Builder>();
        root.set_quality(quality);
        let mut tags = root.init_tags(ids.len() as u32);
        for (i, id) in ids.iter().enumerate() {
            tags.reborrow().get(i as u32).set_id(*id);
        }
        let mut bytes = Vec::new();
        capnp::serialize_packed::write_message(&mut bytes, &message).unwrap();
        STANDARD.encode(bytes)
    }
    #[test]
    fn registry_requires_every_tag_and_excludes_across_alternatives() {
        let queries = [
            clause(&[3], MatchQuality::Unacceptable),
            clause(&[1, 2], MatchQuality::Acceptable),
            clause(&[4], MatchQuality::Preferred),
        ];
        let rows = [
            ("omit", 0, 0),
            ("omit", 1, 0),
            ("omit", 1, 1),
            ("partial", 1, 0),
            ("both", 1, 0),
            ("both", 1, 1),
            ("both", 2, 0),
        ];
        let mut state = json!({"candidates":rows.into_iter().enumerate().map(|(key,(id,clause,tag))|json!({"key":key.to_string(),"match":{"id":id,"clause":clause,"tag":tag}})).collect::<Vec<_>>()});
        match_registry(&queries, &mut state).unwrap();
        assert_eq!(state, json!({"candidates":[{"key":"6"}]}));
    }
}
