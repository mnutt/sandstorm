use crate::shell_capnp as api;
use serde_json::{json, Value};
use std::rc::Rc;

pub struct Installer(pub crate::session::Session, pub crate::observation::Scope);
pub struct Account(pub crate::session::Session);

// The bridge remains an implementation detail; browser payloads are typed.
pub(crate) fn failure(
    error: crate::application_error::Error,
    mut out: api::failure::Builder<'_>,
) -> capnp::Result<()> {
    let (status, message) = error;
    let code = match status.as_u16() {
        400 | 413 | 422 => api::FailureCode::InvalidInput,
        401 => api::FailureCode::SignInRequired,
        402 => api::FailureCode::QuotaExceeded,
        403 => api::FailureCode::PermissionDenied,
        404 => api::FailureCode::NotFound,
        409 => api::FailureCode::Conflict,
        410 => api::FailureCode::Expired,
        429 => api::FailureCode::RateLimited,
        424 => api::FailureCode::ExternalServiceFailed,
        _ => {
            return Err(capnp::Error::failed(
                "The service is unavailable. The operation may not have completed.".into(),
            ))
        }
    };
    out.set_code(code);
    out.set_message(message);
    Ok(())
}
macro_rules! complete {
    ($result:expr, $out:expr, $writer:ident) => {{
        let out = $out;
        match $result {
            Ok(value) => $writer(&value, out.init_value()),
            Err(error) => failure(error, out.init_failure()),
        }
    }};
}
fn url(value: &Value, mut out: api::url::Builder<'_>) -> capnp::Result<()> {
    let url = value["uploadUrl"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| capnp::Error::failed("Invalid upload URL".into()))?;
    out.set_url(url);
    Ok(())
}
fn install_permissions(
    value: &crate::read_model::InstallPermissions,
    mut out: api::install_permissions::Builder<'_>,
) {
    out.set_can_install(value.can_install);
    out.set_can_upload(value.can_upload);
    out.set_install_reason(&value.install_reason);
    out.set_upload_reason(&value.upload_reason);
}
fn catalog(
    value: &crate::read_model::InstallCatalog,
    mut out: api::install_catalog::Builder<'_>,
) -> capnp::Result<()> {
    install_permissions(&value.permissions, out.reborrow().init_permissions());
    out.set_market_url(&value.market_url);
    let rows = &value.updates;
    let mut list = out.init_updates(rows.len() as u32);
    for (i, row) in rows.iter().enumerate() {
        let mut item = list.reborrow().get(i as u32);
        item.set_package_id(&row.package_id);
        item.set_title(&row.title);
        item.set_version(&row.version);
        item.set_url(&row.url);
    }
    Ok(())
}
fn installation(
    value: &crate::read_model::InstallationState,
    mut out: api::installation_state::Builder<'_>,
) -> capnp::Result<()> {
    install_permissions(&value.permissions, out.reborrow().init_permissions());
    out.set_stage(match value.status.as_str() {
        "missing" => api::PackageStage::Missing,
        "download" => api::PackageStage::Download,
        "verify" => api::PackageStage::Verify,
        "unpack" => api::PackageStage::Unpack,
        "analyze" => api::PackageStage::Analyze,
        "ready" => api::PackageStage::Ready,
        "failed" => api::PackageStage::Failed,
        "delete" => api::PackageStage::Delete,
        _ => api::PackageStage::Unknown,
    });
    out.set_package_id(&value.package_id);
    out.set_error(&value.error);
    out.set_app_id(&value.app_id);
    out.set_title(&value.title);
    out.set_description(&value.description);
    out.set_version(&value.version);
    out.set_fingerprint(&value.fingerprint);
    out.set_icon_src(&value.icon_src);
    out.set_installed(value.installed);
    out.set_newer_installed(value.newer_installed);
    out.set_progress(value.progress);
    out.set_older_grains(value.older_grains);
    out.set_newer_grains(value.newer_grains);
    Ok(())
}
fn account(value: &Value, mut out: api::account_state::Builder<'_>) -> capnp::Result<()> {
    let state: crate::read_model::AccountSettings = serde_json::from_value(value.clone())
        .map_err(|_| capnp::Error::failed("Invalid account settings response.".into()))?;
    write_account(&state, out.reborrow())?;
    if let Some(oauth) = value["authorization"].as_object() {
        let mut target = out.reborrow().init_authorization();
        target.set_request(oauth.get("request").and_then(Value::as_str).unwrap_or(""));
        target.set_url(oauth.get("url").and_then(Value::as_str).unwrap_or(""));
        target.set_pending(
            oauth
                .get("pending")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
    }
    Ok(())
}
fn write_account(
    value: &crate::read_model::AccountSettings,
    mut out: api::account_state::Builder<'_>,
) -> capnp::Result<()> {
    out.set_can_invite(value.can_invite);
    out.set_can_delete_own_account(value.can_delete_own_account);
    out.set_email_enabled(value.email_enabled);
    out.set_ldap_enabled(value.ldap_enabled);
    out.set_github_enabled(value.github_enabled);
    out.set_google_enabled(value.google_enabled);
    out.set_oidc_enabled(value.oidc_enabled);
    out.set_saml_enabled(value.saml_enabled);
    let mut emails = out.reborrow().init_emails(value.emails.len() as u32);
    for (i, row) in value.emails.iter().enumerate() {
        let mut item = emails.reborrow().get(i as u32);
        item.set_email(&row.email);
        item.set_verified(row.verified);
        item.set_primary(row.primary);
    }
    let mut credentials = out.init_credentials(value.credentials.len() as u32);
    for (i, row) in value.credentials.iter().enumerate() {
        let mut item = credentials.reborrow().get(i as u32);
        item.set_id(&row.id);
        item.set_service(&row.service);
        item.set_name(&row.name);
        item.set_picture_url(&row.picture_url);
        item.set_login(row.login);
    }
    Ok(())
}

impl api::installer::Server for Installer {
    async fn open(
        self: Rc<Self>,
        params: api::installer::OpenParams,
        mut results: api::installer::OpenResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let id = input.get_package_id()?.to_str()?;
        let url = input.get_url()?.to_str()?;
        results
            .get()
            .set_installation(capnp_rpc::new_client(Installation {
                session: self.0.clone(),
                observations: self.1.clone(),
                id: id.to_owned(),
                url: url.to_owned(),
            }));
        Ok(())
    }

    async fn catalog(
        self: Rc<Self>,
        params: api::installer::CatalogParams,
        mut results: api::installer::CatalogResults,
    ) -> capnp::Result<()> {
        let _ = params;
        let value = self.0.install_catalog().await;
        complete!(value, results.get().init_result(), catalog)
    }
    async fn upload(
        self: Rc<Self>,
        params: api::installer::UploadParams,
        mut results: api::installer::UploadResults,
    ) -> capnp::Result<()> {
        let _ = params;
        if let Some(repo) = &self.0.repository {
            let value = repo
                .check_package_upload(&self.0.token)
                .await
                .map(|_| json!({"uploadUrl":"/upload-package"}))
                .map_err(Into::into);
            return complete!(value, results.get().init_result(), url);
        }
        let operation = "upload";
        let data = json!({});
        let value = self
            .0
            .call("install", json!({"operation":operation,"data":data}))
            .await;
        complete!(value, results.get().init_result(), url)
    }
}
fn write_managed_user(
    user: crate::repository::ManagedUser,
    mut out: api::managed_user::Builder<'_>,
) {
    out.set_id(user.id);
    out.set_name(user.name);
    out.set_handle(user.handle);
    out.set_picture(user.picture);
    out.set_access(user.access);
    out.set_demo(user.demo);
    out.set_suspended(user.suspended);
    out.set_deletion_pending(user.deletion_pending);
    out.set_purging(user.purging);
    out.set_deletion_eligible_at(user.deletion_eligible_at);
    out.set_suspension_initiator(user.suspension_initiator);
    out.set_own_account(user.own);
    out.set_created_at(user.created);
    out.set_last_active(user.last_active);
    out.set_effective_access(user.effective_access);
    let mut credentials = out.init_credentials(user.identities.len() as u32);
    for (i, identity) in user.identities.into_iter().enumerate() {
        let mut c = credentials.reborrow().get(i as u32);
        c.set_id(identity.id);
        c.set_name(identity.name);
        c.set_service(identity.service);
        c.set_login(identity.login);
        c.set_organization_member(identity.organization);
        c.set_created_at(identity.created);
        c.set_last_active(identity.last_active);
        let mut emails = c.init_emails(identity.emails.len() as u32);
        for (index, email) in identity.emails.into_iter().enumerate() {
            let mut e = emails.reborrow().get(index as u32);
            e.set_email(email.email);
            e.set_verified(email.verified);
            e.set_primary(email.primary);
        }
    }
}

impl api::account::Server for Account {
    async fn logout_other_sessions(
        self: Rc<Self>,
        _: api::account::LogoutOtherSessionsParams,
        mut results: api::account::LogoutOtherSessionsResults,
    ) -> capnp::Result<()> {
        let outcome = match &self.0.repository {
            Some(repo) => repo.logout_other_sessions(&self.0.token).await,
            None => Err(crate::repository::Error::Unavailable),
        };
        match outcome {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }

    async fn admin_configuration(
        self: Rc<Self>,
        _: api::account::AdminConfigurationParams,
        mut results: api::account::AdminConfigurationResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_service(capnp_rpc::new_client(crate::admin_config::Service(
                self.0.clone(),
            )));
        Ok(())
    }
    async fn admin_identity(
        self: Rc<Self>,
        _: api::account::AdminIdentityParams,
        mut results: api::account::AdminIdentityResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_service(capnp_rpc::new_client(crate::admin_identity::Service(
                self.0.clone(),
            )));
        Ok(())
    }
    async fn admin_certificates(
        self: Rc<Self>,
        _: api::account::AdminCertificatesParams,
        mut results: api::account::AdminCertificatesResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_service(capnp_rpc::new_client(crate::admin_certs::Service(
                self.0.clone(),
            )));
        Ok(())
    }
    async fn admin_monitoring(
        self: Rc<Self>,
        _: api::account::AdminMonitoringParams,
        mut results: api::account::AdminMonitoringResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_service(capnp_rpc::new_client(crate::admin_monitor::Service(
                self.0.clone(),
            )));
        Ok(())
    }
    async fn admin_resources(
        self: Rc<Self>,
        _: api::account::AdminResourcesParams,
        mut results: api::account::AdminResourcesResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_service(capnp_rpc::new_client(crate::admin_appsnet::Service(
                self.0.clone(),
            )));
        Ok(())
    }

    async fn read_profile(
        self: Rc<Self>,
        _: api::account::ReadProfileParams,
        mut results: api::account::ReadProfileResults,
    ) -> capnp::Result<()> {
        match self.0.profile().await {
            Ok(value) => crate::profile::write(value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn update_profile(
        self: Rc<Self>,
        params: api::account::UpdateProfileParams,
        mut results: api::account::UpdateProfileResults,
    ) -> capnp::Result<()> {
        let profile = params.get()?.get_profile()?;
        let value = self
            .0
            .update_profile(crate::read_model::ProfileEdit {
                expected_version: profile.get_expected_version()?.to_str()?.into(),
                name: profile.get_name()?.to_str()?.into(),
                handle: profile.get_handle()?.to_str()?.into(),
                pronoun: crate::profile::pronoun_name(profile.get_pronoun()?).into(),
            })
            .await;
        match value {
            Ok(value) => crate::profile::write(value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn list_users(
        self: Rc<Self>,
        params: api::account::ListUsersParams,
        mut results: api::account::ListUsersResults,
    ) -> capnp::Result<()> {
        let repo = self
            .0
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Directory unavailable.".into()))?;
        let input = params.get()?;
        let options = input.get_options()?;
        match repo
            .user_directory(
                &self.0.token,
                input.get_search()?.to_str()?,
                input.get_after()?.to_str()?,
                crate::repository::DirectoryOptions {
                    sort: options.get_sort()?,
                    descending: options.get_descending(),
                    roles: [
                        options.get_admins(),
                        options.get_members(),
                        options.get_visitors(),
                    ],
                },
            )
            .await
        {
            Ok(directory) => {
                let mut page = results.get().init_result().init_value();
                page.set_next(directory.next);
                page.set_admins(directory.counts[0]);
                page.set_members(directory.counts[1]);
                page.set_visitors(directory.counts[2]);
                let mut users = page.init_users(directory.users.len() as u32);
                for (i, row) in directory.users.into_iter().enumerate() {
                    write_managed_user(row, users.reborrow().get(i as u32));
                }
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn read_user(
        self: Rc<Self>,
        params: api::account::ReadUserParams,
        mut results: api::account::ReadUserResults,
    ) -> capnp::Result<()> {
        let repo = self
            .0
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Directory unavailable.".into()))?;
        match repo
            .read_user(&self.0.token, params.get()?.get_id()?.to_str()?)
            .await
        {
            Ok(row) => {
                write_managed_user(row, results.get().init_result().init_value());
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn delete_own_account(
        self: Rc<Self>,
        params: api::account::DeleteOwnAccountParams,
        mut results: api::account::DeleteOwnAccountResults,
    ) -> capnp::Result<()> {
        let feedback = params.get()?.get_feedback()?.to_str()?.trim();
        if feedback.chars().count() > 2000 {
            return failure(
                crate::repository::Error::Invalid("Please limit feedback to 2000 characters.")
                    .into(),
                results.get().init_result().init_failure(),
            );
        }
        let repo = self
            .0
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Account unavailable.".into()))?;
        match repo.delete_own_account(&self.0.token).await {
            Ok(id) => {
                let (repo, origin, feedback) =
                    (repo.clone(), self.0.origin.clone(), feedback.to_owned());
                tokio::task::spawn_local(async move {
                    crate::account_purge::notify_deletion(&repo, &id, None, &feedback, &origin)
                        .await;
                });
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn change_user_state(
        self: Rc<Self>,
        params: api::account::ChangeUserStateParams,
        mut results: api::account::ChangeUserStateResults,
    ) -> capnp::Result<()> {
        let repo = self
            .0
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Directory unavailable.".into()))?;
        let args = params.get()?;
        match repo
            .change_user_state(
                &self.0.token,
                args.get_id()?.to_str()?,
                args.get_expected()?,
                args.get_change()?,
            )
            .await
        {
            Ok((row, admin)) => {
                if row.deletion_pending {
                    let (repo, origin, id) = (repo.clone(), self.0.origin.clone(), row.id.clone());
                    tokio::task::spawn_local(async move {
                        crate::account_purge::notify_deletion(
                            &repo,
                            &id,
                            Some(&admin),
                            "",
                            &origin,
                        )
                        .await;
                    });
                }
                write_managed_user(row, results.get().init_result().init_value());
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn set_user_access(
        self: Rc<Self>,
        params: api::account::SetUserAccessParams,
        mut results: api::account::SetUserAccessResults,
    ) -> capnp::Result<()> {
        let repo = self
            .0
            .repository
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("Directory unavailable.".into()))?;
        let input = params.get()?;
        match repo
            .set_user_access(
                &self.0.token,
                input.get_id()?.to_str()?,
                input.get_expected()?,
                input.get_access()?,
            )
            .await
        {
            Ok(row) => {
                write_managed_user(row, results.get().init_result().init_value());
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn create_invitation(
        self: Rc<Self>,
        _: api::account::CreateInvitationParams,
        mut results: api::account::CreateInvitationResults,
    ) -> capnp::Result<()> {
        let Some(repo) = &self.0.repository else {
            return failure(
                crate::repository::Error::Unavailable.into(),
                results.get().init_result().init_failure(),
            );
        };
        match repo.create_invitation(&self.0.token).await {
            Ok(key) => {
                results
                    .get()
                    .init_result()
                    .init_value()
                    .set_url(format!("/signup/{key}"));
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn email_invitation(
        self: Rc<Self>,
        params: api::account::EmailInvitationParams,
        mut results: api::account::EmailInvitationResults,
    ) -> capnp::Result<()> {
        let args = params.get()?;
        let email = args.get_recipient()?.to_str()?.to_owned();
        let subject = args.get_subject()?.to_str()?.to_owned();
        let template = args.get_message()?.to_str()?.to_owned();
        let result = tokio::task::spawn_local(async move {
            crate::mail::send_invitation(&self.0, &email, &subject, &template).await
        })
        .await
        .map_err(|_| capnp::Error::failed("Invitation delivery was interrupted.".into()))?;
        match result {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e, results.get().init_result().init_failure()),
        }
    }
    async fn accept_invitation(
        self: Rc<Self>,
        params: api::account::AcceptInvitationParams,
        mut results: api::account::AcceptInvitationResults,
    ) -> capnp::Result<()> {
        let Some(repo) = &self.0.repository else {
            return failure(
                crate::repository::Error::Unavailable.into(),
                results.get().init_result().init_failure(),
            );
        };
        match repo
            .accept_invitation(&self.0.token, params.get()?.get_key()?.to_str()?)
            .await
        {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
    async fn prepare_picture_upload(
        self: Rc<Self>,
        _: api::account::PreparePictureUploadParams,
        mut results: api::account::PreparePictureUploadResults,
    ) -> capnp::Result<()> {
        match self.0.picture_upload().await {
            Ok(url) => {
                results.get().init_result().init_value().set_url(url);
                Ok(())
            }
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }

    async fn read(
        self: Rc<Self>,
        params: api::account::ReadParams,
        mut results: api::account::ReadResults,
    ) -> capnp::Result<()> {
        let _ = params;
        let value = self.0.account_settings().await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn set_primary_email(
        self: Rc<Self>,
        params: api::account::SetPrimaryEmailParams,
        mut results: api::account::SetPrimaryEmailResults,
    ) -> capnp::Result<()> {
        let value = self
            .0
            .set_primary_email(params.get()?.get_email()?.to_str()?)
            .await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn send_email(
        self: Rc<Self>,
        params: api::account::SendEmailParams,
        mut results: api::account::SendEmailResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .0
            .send_verification_email(input.get_email()?.to_str()?, input.get_allow_login())
            .await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn verify_email(
        self: Rc<Self>,
        params: api::account::VerifyEmailParams,
        mut results: api::account::VerifyEmailResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .0
            .verify_email_credential(
                input.get_email()?.to_str()?,
                input.get_code()?.to_str()?,
                input.get_allow_login(),
            )
            .await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn unlink(
        self: Rc<Self>,
        params: api::account::UnlinkParams,
        mut results: api::account::UnlinkResults,
    ) -> capnp::Result<()> {
        let value = self
            .0
            .change_credential(
                params.get()?.get_credential_id()?.to_str()?,
                crate::domain::CredentialChange::Unlink,
            )
            .await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn set_login_allowed(
        self: Rc<Self>,
        params: api::account::SetLoginAllowedParams,
        mut results: api::account::SetLoginAllowedResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .0
            .change_credential(
                input.get_credential_id()?.to_str()?,
                crate::domain::CredentialChange::SetLoginAllowed(input.get_allowed()),
            )
            .await;
        match value {
            Ok(value) => write_account(&value, results.get().init_result().init_value()),
            Err(error) => failure(error, results.get().init_result().init_failure()),
        }
    }
    async fn link_ldap(
        self: Rc<Self>,
        params: api::account::LinkLdapParams,
        mut results: api::account::LinkLdapResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = match &self.0.repository {
            Some(repo) => repo
                .link_ldap_credential(
                    &self.0.token,
                    input.get_username()?.to_str()?,
                    input.get_password()?.to_str()?,
                )
                .await
                .map_err(Into::into),
            None => Err((
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "Account storage unavailable.".into(),
            )),
        };
        complete!(value, results.get().init_result(), write_account)
    }
    async fn poll_o_auth(
        self: Rc<Self>,
        params: api::account::PollOAuthParams,
        mut results: api::account::PollOAuthResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .0
            .poll_account_link(
                Some(oauth_provider(input.get_provider()?)),
                input.get_request()?.to_str()?,
            )
            .await;
        complete!(value, results.get().init_result(), link_progress)
    }
    async fn poll_saml(
        self: Rc<Self>,
        params: api::account::PollSamlParams,
        mut results: api::account::PollSamlResults,
    ) -> capnp::Result<()> {
        let value = self
            .0
            .poll_account_link(None, params.get()?.get_request()?.to_str()?)
            .await;
        complete!(value, results.get().init_result(), link_progress)
    }
    async fn start_saml(
        self: Rc<Self>,
        _params: api::account::StartSamlParams,
        mut results: api::account::StartSamlResults,
    ) -> capnp::Result<()> {
        let data = json!({});
        let value = self.0.account_operation("samlStart", data).await;
        complete!(value, results.get().init_result(), account)
    }
    async fn finish_saml(
        self: Rc<Self>,
        params: api::account::FinishSamlParams,
        mut results: api::account::FinishSamlResults,
    ) -> capnp::Result<()> {
        let data = json!({"request":params.get()?.get_request()?.to_str()?});
        let value = self.0.account_operation("samlFinish", data).await;
        complete!(value, results.get().init_result(), account)
    }
    async fn cancel_saml(
        self: Rc<Self>,
        params: api::account::CancelSamlParams,
        mut results: api::account::CancelSamlResults,
    ) -> capnp::Result<()> {
        let data = json!({"request":params.get()?.get_request()?.to_str()?});
        let value = self.0.account_operation("samlCancel", data).await;
        complete!(value, results.get().init_result(), account)
    }
    async fn start_o_auth(
        self: Rc<Self>,
        params: api::account::StartOAuthParams,
        mut results: api::account::StartOAuthResults,
    ) -> capnp::Result<()> {
        let value = self
            .oauth(params.get()?.get_provider()?, crate::oauth::Action::Start)
            .await;
        complete!(value, results.get().init_result(), account_authorization)
    }
    async fn finish_o_auth(
        self: Rc<Self>,
        params: api::account::FinishOAuthParams,
        mut results: api::account::FinishOAuthResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .oauth(
                input.get_provider()?,
                crate::oauth::Action::Finish(input.get_request()?.to_str()?),
            )
            .await;
        complete!(value, results.get().init_result(), account_authorization)
    }
    async fn cancel_o_auth(
        self: Rc<Self>,
        params: api::account::CancelOAuthParams,
        mut results: api::account::CancelOAuthResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let value = self
            .oauth(
                input.get_provider()?,
                crate::oauth::Action::Cancel(input.get_request()?.to_str()?),
            )
            .await;
        complete!(value, results.get().init_result(), account_authorization)
    }
}

fn oauth_provider(provider: api::OAuthProvider) -> crate::oauth::Provider {
    match provider {
        api::OAuthProvider::Github => crate::oauth::Provider::Github,
        api::OAuthProvider::Google => crate::oauth::Provider::Google,
        api::OAuthProvider::Oidc => crate::oauth::Provider::Oidc,
    }
}

fn link_progress(
    value: &Option<crate::read_model::AccountSettings>,
    mut out: api::link_progress::Builder<'_>,
) -> capnp::Result<()> {
    match value {
        Some(state) => write_account(state, out.init_completed()),
        None => {
            out.set_pending(());
            Ok(())
        }
    }
}

impl Account {
    async fn oauth(
        &self,
        provider: api::OAuthProvider,
        action: crate::oauth::Action<'_>,
    ) -> Result<crate::oauth::AccountAuthorization, crate::application_error::Error> {
        let provider = oauth_provider(provider);
        if self.0.repository.is_some() {
            return self.0.authorize_account(provider, action).await;
        }
        // Only the standalone test adapter uses JSON for OAuth.
        let name = provider.name();
        let (operation, data) = match action {
            crate::oauth::Action::Start => ("oauthStart", json!({"provider":name})),
            crate::oauth::Action::Finish(request) => {
                ("oauthFinish", json!({"provider":name,"request":request}))
            }
            crate::oauth::Action::Cancel(request) => {
                ("oauthCancel", json!({"provider":name,"request":request}))
            }
        };
        let value = self.0.account_operation(operation, data).await?;
        serde_json::from_value(value).map_err(|_| {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "Invalid account authorization response.".into(),
            )
        })
    }
}
fn account_authorization(
    value: &crate::oauth::AccountAuthorization,
    mut out: api::account_state::Builder<'_>,
) -> capnp::Result<()> {
    write_account(&value.settings, out.reborrow())?;
    if let Some(authorization) = &value.authorization {
        let mut target = out.init_authorization();
        target.set_request(&authorization.request);
        target.set_url(&authorization.url);
        target.set_pending(authorization.pending);
    }
    Ok(())
}

struct Installation {
    observations: crate::observation::Scope,
    session: crate::session::Session,
    id: String,
    url: String,
}
impl Installation {
    async fn call(
        &self,
        operation: &str,
    ) -> Result<crate::read_model::InstallationState, crate::application_error::Error> {
        if self.id.len() != 32 || !self.id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err((
                axum::http::StatusCode::BAD_REQUEST,
                "Invalid package".into(),
            ));
        }
        if matches!(
            operation,
            "confirm" | "downgrade" | "upgrade" | "downgradeGrains"
        ) {
            if let Some(repo) = &self.session.repository {
                if matches!(operation, "upgrade" | "downgradeGrains") {
                    self.session
                        .change_grain_versions(&self.id, operation == "downgradeGrains")
                        .await?;
                } else {
                    repo.confirm_installation(
                        &self.session.token,
                        &self.id,
                        operation == "downgrade",
                    )
                    .await?;
                }
                return repo.installation_state(&self.session.token, &self.id).await.map_err(|error| {
                    let _: crate::application_error::Error = error.into();
                    (axum::http::StatusCode::BAD_GATEWAY, "Installation was committed, but its current status could not be read. Check before trying again.".into())
                });
            }
        }
        if operation == "download" || operation == "retry" {
            if let Some(repo) = &self.session.repository {
                self.session
                    .backend
                    .as_ref()
                    .ok_or_else(crate::backend::unavailable)?;
                repo.request_package(
                    &self.session.token,
                    &self.id,
                    &self.url,
                    operation == "retry",
                )
                .await?;
                return repo.installation_state(&self.session.token, &self.id).await.map_err(|error| {
                    let _: crate::application_error::Error = error.into();
                    (axum::http::StatusCode::BAD_GATEWAY, "Installation was requested, but its current status could not be read. Check before trying again.".into())
                });
            }
        }
        if operation == "status" {
            if let Some(repo) = &self.session.repository {
                return Ok(repo
                    .installation_state(&self.session.token, &self.id)
                    .await?);
            }
        }
        let value = self
            .session
            .call(
                "install",
                json!({"operation":operation,"data":{"packageId":self.id,"url":self.url}}),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| {
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "Invalid installation response.".into(),
            )
        })
    }
}
impl api::installation::Server for Installation {
    async fn read(
        self: Rc<Self>,
        _: api::installation::ReadParams,
        mut results: api::installation::ReadResults,
    ) -> capnp::Result<()> {
        let value = self.call("status").await;
        complete!(value, results.get().init_result(), installation)
    }
    async fn download(
        self: Rc<Self>,
        params: api::installation::DownloadParams,
        mut results: api::installation::DownloadResults,
    ) -> capnp::Result<()> {
        let value = self
            .call(if params.get()?.get_retry() {
                "retry"
            } else {
                "download"
            })
            .await;
        complete!(value, results.get().init_result(), installation)
    }
    async fn confirm(
        self: Rc<Self>,
        params: api::installation::ConfirmParams,
        mut results: api::installation::ConfirmResults,
    ) -> capnp::Result<()> {
        let value = self
            .call(if params.get()?.get_allow_downgrade() {
                "downgrade"
            } else {
                "confirm"
            })
            .await;
        complete!(value, results.get().init_result(), installation)
    }
    async fn upgrade(
        self: Rc<Self>,
        _: api::installation::UpgradeParams,
        mut results: api::installation::UpgradeResults,
    ) -> capnp::Result<()> {
        let value = self.call("upgrade").await;
        complete!(value, results.get().init_result(), installation)
    }
    async fn downgrade_grains(
        self: Rc<Self>,
        _: api::installation::DowngradeGrainsParams,
        mut results: api::installation::DowngradeGrainsResults,
    ) -> capnp::Result<()> {
        let value = self.call("downgradeGrains").await;
        complete!(value, results.get().init_result(), installation)
    }
    async fn watch(
        self: Rc<Self>,
        params: api::installation::WatchParams,
        mut results: api::installation::WatchResults,
    ) -> capnp::Result<()> {
        let observer = params.get()?.get_observer()?;
        let owner = self.clone();
        let scope = self.observations.clone();
        let subscription = scope.spawn(
            async move {
                let mut previous = None;
                let mut watch = owner
                    .session
                    .repository
                    .as_ref()
                    .map(|repo| repo.installation_watch(&owner.session.token, &owner.id));
                loop {
                    let value = match (&owner.session.repository, &mut watch) {
                        (Some(repo), Some(Ok(watch))) => watch
                            .next(repo, previous.as_ref())
                            .await
                            .map_err(Into::into),
                        (_, Some(Err(error))) => Err(error.clone().into()),
                        _ => owner.call("status").await,
                    };
                    let ended = value.is_err();
                    if value.as_ref().ok() != previous.as_ref() || ended {
                        let next = value.as_ref().ok().cloned();
                        let mut request = observer.changed_request();
                        complete!(value, request.get().init_result(), installation)?;
                        tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            request.send().promise,
                        )
                        .await
                        .map_err(|_| {
                            capnp::Error::failed("Installation observer timed out".into())
                        })??;
                        previous = next;
                    }
                    if ended {
                        return Ok(());
                    }
                    if owner.session.repository.is_none() {
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    }
                }
            },
            || {},
        )?;
        results.get().set_subscription(subscription);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn expected_failures_keep_their_code_and_transport_failures_hide_details() {
        for (status, code) in [
            (StatusCode::BAD_REQUEST, api::FailureCode::InvalidInput),
            (StatusCode::UNAUTHORIZED, api::FailureCode::SignInRequired),
            (
                StatusCode::PAYMENT_REQUIRED,
                api::FailureCode::QuotaExceeded,
            ),
            (StatusCode::FORBIDDEN, api::FailureCode::PermissionDenied),
            (StatusCode::NOT_FOUND, api::FailureCode::NotFound),
            (StatusCode::CONFLICT, api::FailureCode::Conflict),
            (StatusCode::GONE, api::FailureCode::Expired),
            (StatusCode::TOO_MANY_REQUESTS, api::FailureCode::RateLimited),
            (
                StatusCode::FAILED_DEPENDENCY,
                api::FailureCode::ExternalServiceFailed,
            ),
        ] {
            let mut message = capnp::message::Builder::new_default();
            failure((status, "Readable explanation".into()), message.init_root()).unwrap();
            let result = message
                .get_root_as_reader::<api::failure::Reader>()
                .unwrap();
            assert_eq!(result.get_code().unwrap(), code);
            assert_eq!(
                result.get_message().unwrap().to_str().unwrap(),
                "Readable explanation"
            );
        }
        let mut message = capnp::message::Builder::new_default();
        let error = failure(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Internal database details".into(),
            ),
            message.init_root(),
        )
        .unwrap_err();
        assert!(!error.to_string().contains("Internal database details"));
        assert!(error.to_string().contains("may not have completed"));
    }
}
