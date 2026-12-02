use crate::{session::Session, shell_capnp::admin_configuration as api, workflow::failure};
use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::{IntoResponse, Response},
    Json,
};
use mongodb::bson::doc;
use std::rc::Rc;

pub(crate) struct Service(pub Session);

pub(crate) async fn public_configuration(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(repo) = &state.auth.repository else {
        return Json(serde_json::json!({})).into_response();
    };
    let token = crate::auth::cookie(&headers, crate::auth::SESSION);
    match repo.public_shell_configuration(token.as_deref()).await {
        Ok(value) => ([(header::CACHE_CONTROL, "private, no-store")], Json(value)).into_response(),
        Err(e) => crate::auth::error(e.into()),
    }
}

impl Service {
    fn repo(&self) -> capnp::Result<&crate::repository::Repository> {
        self.0
            .repository
            .as_deref()
            .ok_or_else(|| capnp::Error::failed("Configuration storage unavailable.".into()))
    }
}

macro_rules! complete {
    ($result:expr, $out:expr) => {
        match $result {
            Ok(()) => {
                $out.init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), $out.init_failure()),
        }
    };
}

impl api::Server for Service {
    async fn read(
        self: Rc<Self>,
        _: api::ReadParams,
        mut results: api::ReadResults,
    ) -> capnp::Result<()> {
        let mut out = results.get().init_result();
        match self
            .repo()?
            .admin_configuration(&self.0.token, out.reborrow().init_value())
            .await
        {
            Ok(()) => Ok(()),
            Err(e) => failure(e.into(), out.init_failure()),
        }
    }
    async fn save_app_sources(
        self: Rc<Self>,
        params: api::SaveAppSourcesParams,
        mut results: api::SaveAppSourcesResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "appMarketUrl": v.get_app_market_url()?.to_str()?,
            "appUpdatesEnabled": v.get_app_updates_enabled(),
            "appIndexUrl": v.get_app_index_url()?.to_str()?,
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn save_maintenance(
        self: Rc<Self>,
        params: api::SaveMaintenanceParams,
        mut results: api::SaveMaintenanceResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "adminAlert": v.get_admin_alert()?.to_str()?,
            "adminAlertTime": v.get_admin_alert_time()?.to_str()?,
            "adminAlertUrl": v.get_admin_alert_url()?.to_str()?,
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn save_networking(
        self: Rc<Self>,
        params: api::SaveNetworkingParams,
        mut results: api::SaveNetworkingResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "ipBlacklist": v.get_ip_blacklist()?.to_str()?,
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn save_personalization(
        self: Rc<Self>,
        params: api::SavePersonalizationParams,
        mut results: api::SavePersonalizationResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "serverTitle": v.get_server_title()?.to_str()?,
            "splashUrl": v.get_splash_url()?.to_str()?,
            "signupDialog": v.get_signup_dialog()?.to_str()?,
            "termsUrl": v.get_terms_url()?.to_str()?,
            "privacyUrl": v.get_privacy_url()?.to_str()?,
            "whitelabelCustomLoginProviderName": v.get_whitelabel_custom_login_provider_name()?.to_str()?,
            "whitelabelHideSendFeedback": v.get_whitelabel_hide_send_feedback(),
            "whitelabelHideTroubleshooting": v.get_whitelabel_hide_troubleshooting(),
            "whiteLabelHideAbout": v.get_white_label_hide_about(),
            "whitelabelUseServerTitleForHomeText": v.get_whitelabel_use_server_title_for_home_text(),
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn save_organization(
        self: Rc<Self>,
        params: api::SaveOrganizationParams,
        mut results: api::SaveOrganizationResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "organizationMembership": {
                "emailToken": {"enabled":v.get_email_enabled(), "domain":v.get_email_domain()?.to_str()?},
                "google": {"enabled":v.get_google_enabled(), "domain":v.get_google_domain()?.to_str()?},
                "ldap": {"enabled":v.get_ldap_enabled()},
                "saml": {"enabled":v.get_saml_enabled()},
                "oidc": {"enabled":v.get_oidc_enabled()},
            },
            "organizationSettings":{"disallowGuests":v.get_disallow_guests(),"shareContacts":v.get_share_contacts()},
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn save_hosting_management(
        self: Rc<Self>,
        params: api::SaveHostingManagementParams,
        mut results: api::SaveHostingManagementResults,
    ) -> capnp::Result<()> {
        let v = params.get()?.get_settings()?;
        let fields = doc! {
            "quotaEnabled": v.get_quota_enabled(),
            "quotaLdapAttribute": v.get_quota_ldap_attribute()?.to_str()?,
            "billingPromptUrl": v.get_billing_prompt_url()?.to_str()?,
            "quotaLdapEnabled": v.get_quota_enabled(),
        };
        complete!(
            self.repo()?
                .save_configuration(&self.0.token, fields, v.get_revision()?.to_str()?)
                .await,
            results.get().init_result()
        )
    }
    async fn upload_logo(
        self: Rc<Self>,
        params: api::UploadLogoParams,
        mut results: api::UploadLogoResults,
    ) -> capnp::Result<()> {
        complete!(
            self.repo()?
                .configure_logo(&self.0.token, Some(params.get()?.get_content()?))
                .await,
            results.get().init_result()
        )
    }
    async fn reset_logo(
        self: Rc<Self>,
        _: api::ResetLogoParams,
        mut results: api::ResetLogoResults,
    ) -> capnp::Result<()> {
        complete!(
            self.repo()?.configure_logo(&self.0.token, None).await,
            results.get().init_result()
        )
    }
}
