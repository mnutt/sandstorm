mod selection;
use selection::{Action, Outcome, Selection};
pub(crate) mod catalog;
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
        target: catalog::OfferedView,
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
    session: String,
    next_check: Cell<i64>,
}

pub(crate) struct Request {
    grain: Rc<Lease>,
    path: Vec<String>,
    descriptors: Vec<String>,
    requesters: Vec<String>,
    catalog: RefCell<catalog::Catalog>,
    page_lock: tokio::sync::Mutex<()>,
    page_cancel: tokio_util::sync::CancellationToken,
    provider: Rc<tokio::sync::Mutex<Option<Rc<HostedProvider>>>>,
    pending_grant: Rc<tokio::sync::Mutex<Option<String>>>,
    selection_reserved: Cell<bool>,
    expires: tokio::time::Instant,
    canceled: Rc<Cell<bool>>,
    email_query: Option<crate::repository::EmailQuery>,
    email_addresses: HashMap<String, String>,
    can_add_email: bool,
    sent_email: RefCell<Option<EmailChallenge>>,
    parent: Option<Weak<Request>>,
    child: RequestSlot,
    http: HashMap<String, crate::repository::HttpChoice>,
    oauth: RefCell<Option<PendingOAuth>>,
    payment_acceptor: bool,
    registry_started: Cell<bool>,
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
            catalog: Default::default(),
            page_lock: Default::default(),
            page_cancel: parent
                .as_ref()
                .map(|p| p.page_cancel.child_token())
                .unwrap_or_default(),
            provider: Default::default(),
            pending_grant: Default::default(),
            selection_reserved: Cell::new(false),
            canceled: Default::default(),
            email_query: None,
            email_addresses: Default::default(),
            can_add_email: false,
            sent_email: Default::default(),
            parent: parent.as_ref().map(Rc::downgrade),
            child: Default::default(),
            http: Default::default(),
            oauth: Default::default(),
            payment_acceptor: false,
            registry_started: Default::default(),
            cleaned: Default::default(),
        };
        let slot = parent
            .as_ref()
            .map_or(&request.grain.powerbox_slot, |p| &p.child);
        slot.reserve(&request.canceled, expires)?;
        request.check_live()?;
        let session = request.grain.session();
        if session.repository.is_none() {
            request.registry_started.set(true);
            let state = request
                .call("begin", json!({"query":request.descriptors}))
                .await?;
            return Ok((request, state));
        }
        let clauses = tokio::select! {
            _ = request.page_cancel.cancelled() => return Err(closed()),
            _ = tokio::time::sleep_until(request.expires) => return Err(closed()),
            parsed = descriptor::parse_query(&request.descriptors) => parsed?,
        };
        request.catalog.get_mut().clauses = std::sync::Arc::new(clauses);
        let (mut matches, cursor) = request.page().await?;
        request.payment_acceptor = matches.payment_acceptor;
        let mut rows = Vec::new();
        if matches.payment_acceptor {
            rows.push(json!({"key":"payment-acceptor","title":"Accept payments through the server’s Stripe account","paymentAcceptor":true,"preferred":matches.prefer_payment_acceptor}));
        }
        for (i, (choice, mut card)) in matches.http.drain(..).enumerate() {
            let key = format!("http-{i}");
            card["key"] = json!(key);
            rows.push(card);
            request.http.insert(key, choice);
        }
        if let Some((query, choices)) = matches.email.take() {
            request.email_query = Some(query);
            for (i, address) in choices.addresses.into_iter().enumerate() {
                let key = format!("email-{i}");
                rows.push(json!({"key":key,"title":address,"preferred":choices.preferred_addresses.contains(&address)}));
                request.email_addresses.insert(key, address);
            }
            if choices.add {
                request.can_add_email = choices.enabled;
                rows.push(json!({"key":"email-new","title":"Verify a new email address","emailInput":true,"preferred":choices.prefer_add,"disabledReason":if choices.enabled {""} else {"An administrator must enable email sign-in before email verification can be used."}}));
            }
        }
        request.check_live()?;
        let catalog = request.catalog.get_mut();
        catalog.append(&mut matches, cursor, rows);
        let reply = catalog.reply(matches.payment_source);
        Ok((request, reply))
    }

    async fn select(
        self: &Rc<Self>,
        data: Selection<'_>,
    ) -> Result<Outcome, crate::application_error::Error> {
        self.check_live()?;
        if self
            .oauth
            .borrow()
            .as_ref()
            .is_some_and(|p| !matches!(data.action, Action::FinishOAuth) || data.key != p.key)
        {
            return Err((
                StatusCode::CONFLICT,
                "Finish or cancel the current authorization.".into(),
            ));
        }
        run_selection(&self.selection_reserved, self.select_reserved(data)).await
    }

    async fn select_reserved(
        self: &Rc<Self>,
        data: Selection<'_>,
    ) -> Result<Outcome, crate::application_error::Error> {
        if matches!(data.action, Action::Hosted) && self.grain.session().repository.is_some() {
            let key = data.key;
            let grain_id = self
                .catalog
                .borrow()
                .hosted
                .get(key)
                .cloned()
                .ok_or((StatusCode::BAD_REQUEST, "Unknown hosted provider.".into()))?;
            let request = self.clone();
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
        let key = data.key;
        let mode = &data.action;
        let session = self.grain.session();
        let native_choice = match (mode, &session.repository) {
            (_, Some(repo)) if self.http.contains_key(key) => {
                use crate::repository::{HttpChoice, ServiceChoice};
                let (url, credential) = match (&self.http[key], mode) {
                    (HttpChoice::Custom, Action::Url { url }) => (*url, None),
                    (HttpChoice::Direct(url), Action::Direct) => (url.as_str(), None),
                    (
                        HttpChoice::OAuth {
                            provider, scopes, ..
                        },
                        Action::StartOAuth,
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
                        let started = service
                            .start_http(repo, &binding, &format!("link:{}", session.token), scopes)
                            .await?;
                        let pending = PendingOAuth {
                            key: key.into(),
                            service: service.clone(),
                            binding,
                            request: started.request.clone(),
                        };
                        self.check_live()?;
                        self.oauth.replace(Some(pending));
                        return Ok(Outcome::Oauth {
                            request: started.request,
                            url: started.url,
                        });
                    }
                    (HttpChoice::OAuth { url, .. }, Action::FinishOAuth) => {
                        let pending = self.oauth.take().ok_or((
                            StatusCode::BAD_REQUEST,
                            "Start authorization first.".into(),
                        ))?;
                        let credential = pending
                            .service
                            .finish_http(&pending.binding, &pending.request)?;
                        self.check_live()?;
                        let Some(credential) = credential else {
                            self.oauth.replace(Some(pending));
                            return Ok(Outcome::Waiting);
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
            (Action::AcceptPayments { invoice }, _)
                if key == "payment-acceptor" && self.payment_acceptor =>
            {
                Some(GrantChoice::Service(
                    crate::repository::ServiceChoice::PaymentAcceptor {
                        sender: invoice.sender.trim().into(),
                        return_address: invoice.return_address.trim().into(),
                        settings_url: invoice.settings_url.trim().into(),
                    },
                    String::new(),
                ))
            }
            (Action::Identity { .. } | Action::Direct, _)
                if self.catalog.borrow().services.contains_key(key) =>
            {
                let choice = self.catalog.borrow().services[key].clone();
                if matches!(choice, crate::repository::ServiceChoice::Identity { .. })
                    != matches!(mode, Action::Identity { .. })
                {
                    return Err((StatusCode::BAD_REQUEST, "Invalid service selection.".into()));
                }
                let role = match mode {
                    Action::Identity { role } => *role,
                    _ => "",
                };
                Some(GrantChoice::Service(choice, role.into()))
            }
            (Action::View { role }, Some(_)) => Some(GrantChoice::Candidate {
                target: self
                    .catalog
                    .borrow()
                    .views
                    .get(key)
                    .ok_or((StatusCode::BAD_REQUEST, "Unknown grain view.".into()))?
                    .clone(),
                role: (*role).into(),
            }),
            (Action::Webkey { url }, Some(_)) => Some(GrantChoice::Webkey((*url).into())),
            (Action::Direct, _) if self.email_addresses.contains_key(key) => {
                Some(GrantChoice::Email {
                    query: self.email_query.clone().expect("native email query"),
                    address: self.email_addresses[key].clone(),
                    code: None,
                })
            }
            (Action::SendEmail { email: address }, Some(repo))
                if key == "email-new" && self.can_add_email =>
            {
                let address = *address;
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
                return Ok(Outcome::Email {
                    address: address.into(),
                });
            }
            (Action::VerifyEmail { code }, _) if key == "email-new" && self.can_add_email => {
                let sent = self.sent_email.borrow();
                let challenge = sent.as_ref().ok_or((
                    StatusCode::BAD_REQUEST,
                    "Send a verification code first.".into(),
                ))?;
                let code = code.trim();
                let bound_code = format!("{}:{code}", challenge.nonce);
                if crate::repository::hash(&bound_code) != challenge.digest {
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
        if session.repository.is_some() {
            return Err((StatusCode::BAD_REQUEST, "Unknown Powerbox option.".into()));
        }
        // The bridge can report a policy error after performing an external write.
        let response = self
            .call("select", json!(data))
            .await
            .map_err(unconfirmed_selection)?;
        selection::bridge_outcome(response)
    }

    async fn issue_grant(
        &self,
        choice: GrantChoice,
    ) -> Result<Outcome, crate::application_error::Error> {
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
                repo.issue_powerbox_view(
                    &session.token,
                    &self.requesters,
                    &target.target,
                    &role,
                    &token,
                    &target.title,
                    &target.revision,
                )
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
        Ok(Outcome::Complete { token, descriptor })
    }

    async fn open_hosted(
        &self,
        grain_id: String,
    ) -> Result<Outcome, crate::application_error::Error> {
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
            session: view.lease.clone(),
            next_check: Cell::new(0),
        }));
        if let Err(closed) = self.check_live() {
            repo.close_provider(requester, &view.lease)
                .await
                .map_err(|e| unconfirmed_selection(e.into()))?;
            return Err(closed);
        }
        Ok(Outcome::Provider {
            origin: view.origin,
            title: view.title,
            url: view.url,
        })
    }

    async fn poll_hosted(
        &self,
        repo: &crate::repository::Repository,
    ) -> Result<Option<(String, String)>, crate::application_error::Error> {
        self.check_live()?;
        let provider = self.provider.lock().await.clone().ok_or_else(closed)?;
        let result = repo
            .wait_provider(
                &self.grain.session().token,
                &self.requesters,
                &provider.session,
                &provider.next_check,
            )
            .await?;
        self.check_live()?;
        Ok(result)
    }

    // Own the cleanup inputs so Drop can finish the same operation after the
    // request capability (or a pending cancellation RPC) is released.
    fn cleanup(
        &self,
    ) -> impl Future<Output = Result<(), crate::application_error::Error>> + 'static {
        self.page_cancel.cancel();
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

fn correctable_selection(status: StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 404 | 413 | 422)
}

fn unconfirmed_selection(
    error: crate::application_error::Error,
) -> crate::application_error::Error {
    if correctable_selection(error.0) {
        (
            StatusCode::FAILED_DEPENDENCY,
            "The selection outcome could not be confirmed. Close the request before trying again."
                .into(),
        )
    } else {
        error
    }
}

async fn run_selection(
    reserved: &Cell<bool>,
    operation: impl Future<Output = Result<Outcome, crate::application_error::Error>>,
) -> Result<Outcome, crate::application_error::Error> {
    if reserved.replace(true) {
        return Err((
            StatusCode::CONFLICT,
            "This request already has a selection.".into(),
        ));
    }
    // A dropped RPC can leave a detached grant write in flight. Release only
    // after a definite rejection or a response requesting more user input.
    let result = operation.await;
    if match &result {
        Ok(state) => matches!(
            state,
            Outcome::Waiting | Outcome::Oauth { .. } | Outcome::Email { .. }
        ),
        Err((status, _)) => correctable_selection(*status),
    } {
        reserved.set(false);
    }
    result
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
    let wait_for_result = operation == "poll";
    let mut operation = operation.to_owned();
    for id in path.iter().skip(1).rev() {
        data = json!({"mode":"nested","nestedRequest":id,"nestedOperation":operation,"nestedInput":data});
        operation = "select".to_owned();
    }
    data["request"] = json!(path[0]);
    data["operation"] = json!(operation);
    if wait_for_result {
        data["waitForResult"] = json!(true);
    }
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
            choices.set_has_more(v["hasMore"].as_bool().unwrap_or(false));
            choices.set_legacy(v["legacy"].as_bool().unwrap_or(false));
            let rows = v["candidates"]
                .as_array()
                .ok_or_else(|| capnp::Error::failed("Invalid candidates".into()))?;
            let mut list = choices.init_candidates(rows.len() as u32);
            for (i, row) in rows.iter().enumerate() {
                let mut item = list.reborrow().get(i as u32);
                item.set_key(text(row, "key"));
                item.set_preferred(row["preferred"].as_bool().unwrap_or(false));
                item.set_title(text(row, "title"));
                item.set_detail(text(row, "detail"));
                item.set_icon_src(text(row, "iconSrc"));
                item.set_disabled_reason(text(row, "disabledReason"));
                item.set_identity(row["identity"].as_bool().unwrap_or(false));
                item.set_ui_view(row["uiView"].as_bool().unwrap_or(false));
                item.set_hosted_object(row["hostedObject"].as_bool().unwrap_or(false));
                item.set_payment_acceptor(row["paymentAcceptor"].as_bool().unwrap_or(false));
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
        let selection = Selection::read(params.get()?.get_selection()?)?;
        match Request::select(&self, selection).await {
            Ok(value @ Outcome::Complete { .. }) if self.grain.session().repository.is_some() => {
                let mut pending = self.pending_grant.lock().await;
                if let Err(error) = self.check_live() {
                    return crate::workflow::failure(
                        error,
                        results.get().init_result().init_failure(),
                    );
                }
                value.write(results.get().init_result().init_value());
                *pending = None;
                Ok(())
            }
            Ok(value) => {
                value.write(results.get().init_result().init_value());
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn more(
        self: Rc<Self>,
        _: powerbox_request::MoreParams,
        mut results: powerbox_request::MoreResults,
    ) -> capnp::Result<()> {
        match self.next_candidates().await {
            Ok(state) => write(&state, results.get().init_result().init_value()),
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
        let out = results.get().init_result();
        if let Some(repo) = &self.grain.session().repository {
            match self.poll_hosted(repo).await {
                Ok(Some((token, descriptor))) => {
                    let mut complete = out.init_value().init_complete();
                    complete.set_token(&token);
                    complete.set_descriptor(&descriptor);
                }
                Ok(None) => out.init_value().set_waiting(()),
                Err(error) => return crate::workflow::failure(error, out.init_failure()),
            }
            Ok(())
        } else {
            match self.call("poll", json!({})).await {
                Ok(value) => write(&value, out.init_value()),
                Err(error) => crate::workflow::failure(error, out.init_failure()),
            }
        }
    }
    async fn acknowledge(
        self: Rc<Self>,
        params: powerbox_request::AcknowledgeParams,
        _: powerbox_request::AcknowledgeResults,
    ) -> capnp::Result<()> {
        let token = params.get()?.get_token()?.to_str()?;
        let failed = |(_, message)| capnp::Error::failed(message);
        self.check_live().map_err(failed)?;
        let session = self.grain.session();
        if let Some(repo) = &session.repository {
            let provider = self
                .provider
                .lock()
                .await
                .clone()
                .ok_or_else(|| failed(closed()))?;
            repo.acknowledge_provider(&session.token, &self.requesters, &provider.session, token)
                .await
                .map_err(|error| failed(error.into()))?;
        } else {
            self.call("acknowledge", json!({"deliveredToken":token}))
                .await
                .map_err(failed)?;
        }
        Ok(())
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
mod selection_tests {
    use super::*;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn selection_reopens_only_after_a_definite_rejection_or_next_step() {
        let reserved = Cell::new(false);
        for code in [
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ] {
            let failure = (code, "rejected".into());
            assert_eq!(
                run_selection(&reserved, ready(Err(failure.clone()))).await,
                Err(failure)
            );
            assert!(!reserved.get());
        }
        run_selection(
            &reserved,
            ready(Ok(Outcome::Email {
                address: "a@b.test".into(),
            })),
        )
        .await
        .unwrap();
        assert!(!reserved.get());
        run_selection(
            &reserved,
            ready(Ok(Outcome::Complete {
                token: "token".into(),
                descriptor: String::new(),
            })),
        )
        .await
        .unwrap();
        assert!(reserved.get());
    }

    #[tokio::test]
    async fn lost_replies_and_uncertain_selection_errors_keep_the_reservation() {
        let reserved = Cell::new(false);
        {
            let mut first = Box::pin(run_selection(&reserved, pending()));
            assert!(futures::poll!(&mut first).is_pending());
            let second = run_selection(&reserved, async { panic!("duplicate write") }).await;
            assert_eq!(second.unwrap_err().0, StatusCode::CONFLICT);
        }
        assert!(reserved.get());
        for error in [
            (StatusCode::BAD_GATEWAY, "lost response".into()),
            unconfirmed_selection((StatusCode::FORBIDDEN, "late bridge rejection".into())),
        ] {
            let reserved = Cell::new(false);
            assert!(run_selection(&reserved, ready(Err(error))).await.is_err());
            assert!(reserved.get());
        }
    }
}
