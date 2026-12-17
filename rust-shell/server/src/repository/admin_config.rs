//! Only the selected public presentation fields may leave the repository anonymously.
use super::{
    error::storage_error,
    presentation::{at, date, encode},
    profile::PictureTarget,
    Error, Repository,
};
use crate::shell_capnp::admin_configuration as api;
use mongodb::bson::{doc, Bson, DateTime, Document};
use serde_json::{json, Value};

pub(super) const PUBLIC: &[&str] = &[
    "adminAlert",
    "adminAlertTime",
    "adminAlertUrl",
    "serverTitle",
    "splashUrl",
    "signupDialog",
    "termsUrl",
    "privacyUrl",
    "whitelabelCustomLoginProviderName",
    "whitelabelHideSendFeedback",
    "whitelabelHideTroubleshooting",
    "whiteLabelHideAbout",
    "whitelabelUseServerTitleForHomeText",
    "whitelabelCustomLogoAssetId",
    "billingPromptUrl",
];
const ADMIN: &[&str] = &[
    "appMarketUrl",
    "appUpdatesEnabled",
    "appIndexUrl",
    "ipBlacklist",
    "organizationMembership",
    "organizationSettings",
    "quotaEnabled",
    "quotaLdapAttribute",
    "quotaLdapEnabled",
    "emailToken",
    "google",
    "ldap",
    "saml",
    "oidc",
];

const SIGNUP: &str = "You've been invited to join this Sandstorm server!";
fn text<'a>(values: &'a Document, path: &str, fallback: &'a str) -> &'a str {
    at(values, path).and_then(Bson::as_str).unwrap_or(fallback)
}
fn flag(values: &Document, path: &str) -> bool {
    at(values, path).and_then(Bson::as_bool).unwrap_or(false)
}
fn logo_url(values: &Document) -> String {
    let id = text(values, "whitelabelCustomLogoAssetId", "");
    if id.is_empty() {
        String::new()
    } else {
        format!("/image-assets/{}", encode(id))
    }
}

impl Repository {
    async fn configuration_values(&self, keys: Vec<&str>) -> Result<Document, Error> {
        let rows = self
            .aggregate(
                "settings",
                vec![
                    doc! {"$match":{"_id":{"$in":keys}}},
                    doc! {"$project":{"value":1}},
                ],
            )
            .await?;
        let mut values = Document::new();
        for mut row in rows {
            if let (Some(Bson::String(key)), Some(value)) = (row.remove("_id"), row.remove("value"))
            {
                values.insert(key, value);
            }
        }
        Ok(values)
    }
    // One read per settings change for the whole server, independent of login.
    // Reopening the Mongo change stream also invalidates the cached projection.
    pub(super) async fn refresh_configuration(
        owner: std::sync::Weak<Self>,
        mut dirty: tokio::sync::watch::Receiver<()>,
    ) {
        while dirty.changed().await.is_ok() {
            loop {
                let Some(repo) = owner.upgrade() else { return };
                match repo.configuration_values(PUBLIC.to_vec()).await {
                    Ok(values) => {
                        let next = public_configuration(&values, &repo.main_url, &repo.wildcard);
                        if repo.configuration.send_if_modified(|current| {
                            if *current == next {
                                return false;
                            }
                            *current = next;
                            true
                        }) {
                            // Wake the root without invalidating grain and app menus.
                            repo.changes.send_modify(|_| {});
                        }
                        break;
                    }
                    Err(_) => {
                        drop(repo);
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        }
    }

    pub(crate) fn public_configuration(&self) -> tokio::sync::watch::Receiver<Value> {
        self.configuration.subscribe()
    }

    pub(super) fn viewer_configuration(&self, user: &Document) -> String {
        // Never put viewer data in the public watch channel.
        let mut result = self.configuration.borrow().clone();
        if result["adminAlert"]
            .as_str()
            .is_some_and(|s| s.contains("$ACCOUNT_EXPIRES"))
        {
            result["accountExpires"] = json!(date(user.get("expires")));
        }
        if ["termsUrl", "privacyUrl"]
            .iter()
            .any(|key| result[*key].as_str().is_some_and(|url| !url.is_empty()))
        {
            result["needsPolicyAgreement"] =
                json!(!user.get_bool("hasCompletedSignup").unwrap_or(false));
        }
        result.to_string()
    }

    pub(crate) async fn admin_configuration(
        &self,
        token: &str,
        out: api::state::Builder<'_>,
    ) -> Result<(), Error> {
        self.admin_id(token).await?;
        let values = self.configuration_values([PUBLIC, ADMIN].concat()).await?;
        self.admin_id(token).await?;
        write_state(&values, out);
        Ok(())
    }

    pub(crate) async fn save_configuration(
        &self,
        token: &str,
        mut fields: Document,
        expected: &str,
    ) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let result = async {
            if !expected.is_empty() {
                let mut current = Document::new();
                let keys: Vec<_> = fields.keys().collect();
                let mut cursor = self
                    .db
                    .collection::<Document>("settings")
                    .find(doc! {"_id":{"$in":keys}})
                    .projection(doc! {"value":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.configuration_revision"))?;
                while let Some(row) = cursor
                    .next(&mut *tx)
                    .await
                    .transpose()
                    .map_err(storage_error("admin.configuration_revision"))?
                {
                    if let (Ok(key), Some(value)) = (row.get_str("_id"), row.get("value")) {
                        current.insert(key, value.clone());
                    }
                }
                if revision(&current, fields.keys().map(String::as_str)) != expected {
                    return Err(Error::Invalid(
                        "These settings changed. Reload before saving.",
                    ));
                }
            }
            prepare(&mut fields, &self.main_url, &self.wildcard)?;
            self.ldap_settings_edited(tx, &fields).await?;
            for (key, value) in fields {
                self.db
                    .collection::<Document>("settings")
                    .update_one(doc! {"_id":key}, doc! {"$set":{"value":value}})
                    .upsert(true)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.save_configuration"))?;
            }
            Ok(())
        }
        .await;
        write.finish(result).await
    }

    pub(crate) async fn configure_logo(
        &self,
        token: &str,
        content: Option<&[u8]>,
    ) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let result = async {
            if let Some(bytes) = content {
                return self
                    .replace_picture(tx, &PictureTarget::LoginLogo, bytes)
                    .await;
            }
            let previous = self
                .db
                .collection::<Document>("settings")
                .find_one_and_delete(doc! {"_id":"whitelabelCustomLogoAssetId"})
                .session(&mut *tx)
                .await
                .map_err(storage_error("admin.reset_logo"))?;
            if let Some(id) = previous.as_ref().and_then(|row| row.get_str("value").ok()) {
                let assets = self.db.collection::<Document>("staticAssets");
                assets
                    .update_one(
                        doc! {"_id":id,"refcount":{"$gt":0}},
                        doc! {"$inc":{"refcount":-1}},
                    )
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.reset_logo"))?;
                assets
                    .delete_one(doc! {"_id":id,"refcount":0})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.reset_logo"))?;
            }
            Ok(())
        }
        .await;
        write.finish(result).await
    }
}

// Splash frames are limited to a single host label on the server's configured wildcard.
fn allowed_splash(url: &reqwest::Url, origin: &reqwest::Url, wildcard: &str) -> bool {
    let Ok(sample) = reqwest::Url::parse(&format!(
        "{}://{}",
        origin.scheme(),
        wildcard.replace('*', "splashmarker")
    )) else {
        return false;
    };
    let Some((prefix, suffix)) = sample
        .host_str()
        .and_then(|host| host.split_once("splashmarker"))
    else {
        return false;
    };
    let label = url
        .host_str()
        .and_then(|host| host.strip_prefix(prefix))
        .and_then(|host| host.strip_suffix(suffix));
    url.scheme() == origin.scheme()
        && url.port_or_known_default() == sample.port_or_known_default()
        && url.origin() != origin.origin()
        && label.is_some_and(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        })
}

fn display_url(value: &str, origin: &reqwest::Url) -> Option<reqwest::Url> {
    if value.trim().is_empty() {
        return None;
    }
    let url = origin.join(value).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn prepare(fields: &mut Document, origin: &reqwest::Url, wildcard: &str) -> Result<(), Error> {
    if let Ok(value) = fields.get_str("adminAlertTime") {
        let date = if value.is_empty() {
            Bson::Null
        } else {
            Bson::DateTime(
                DateTime::parse_rfc3339_str(value)
                    .map_err(|_| Error::Invalid("Invalid maintenance time."))?,
            )
        };
        fields.insert("adminAlertTime", date);
    }
    for key in ["appMarketUrl", "appIndexUrl"] {
        if let Ok(url) = fields.get_str(key) {
            if !url.is_empty() {
                super::installations::http_url(url).map_err(|_| {
                    Error::Invalid("Enter an HTTP or HTTPS URL without credentials.")
                })?;
            }
        }
    }
    for key in [
        "splashUrl",
        "termsUrl",
        "privacyUrl",
        "adminAlertUrl",
        "billingPromptUrl",
    ] {
        if let Ok(value) = fields.get_str(key) {
            if value.is_empty() {
                continue;
            }
            let url = display_url(value, origin).ok_or(Error::Invalid(
                "Enter an HTTP or HTTPS link without credentials.",
            ))?;
            if key == "splashUrl" && !allowed_splash(&url, origin, wildcard) {
                return Err(Error::Invalid(
                    "Host the splash page on this server’s wildcard domain.",
                ));
            }
        }
    }
    if let Ok(list) = fields.get_str("ipBlacklist") {
        for line in list.lines().map(str::trim).filter(|v| !v.is_empty()) {
            let (ip, prefix) = line
                .split_once('/')
                .map_or((line, None), |(ip, bits)| (ip, Some(bits)));
            let ip: std::net::IpAddr = ip.parse().map_err(|_| {
                Error::Invalid("Enter one IPv4 or IPv6 address or CIDR range per line.")
            })?;
            if prefix.is_some_and(|p| {
                !p.parse::<u8>()
                    .is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 })
            }) {
                return Err(Error::Invalid("Invalid IP network prefix length."));
            }
        }
    }
    Ok(())
}

fn public_configuration(values: &Document, origin: &reqwest::Url, wildcard: &str) -> Value {
    let link = |key| display_url(text(values, key, ""), origin);
    let splash = link("splashUrl").filter(|url| allowed_splash(url, origin, wildcard));

    json!({
        "adminAlert": text(values, "adminAlert", ""),
        "adminAlertTime": date(values.get("adminAlertTime")),
        "adminAlertUrl": link("adminAlertUrl").map(String::from).unwrap_or_default(),
        "serverTitle": text(values, "serverTitle", ""),
        "splashUrl": splash.map(String::from).unwrap_or_default(),
        "signupDialog": text(values, "signupDialog", SIGNUP),
        "termsUrl": link("termsUrl").map(String::from).unwrap_or_default(),
        "privacyUrl": link("privacyUrl").map(String::from).unwrap_or_default(),
        "whitelabelCustomLoginProviderName": text(values, "whitelabelCustomLoginProviderName", ""),
        "whitelabelHideSendFeedback": flag(values, "whitelabelHideSendFeedback"),
        "whitelabelHideTroubleshooting": flag(values, "whitelabelHideTroubleshooting"),
        "whiteLabelHideAbout": flag(values, "whiteLabelHideAbout"),
        "whitelabelUseServerTitleForHomeText": flag(values, "whitelabelUseServerTitleForHomeText"),
        "logoUrl": logo_url(values),
        "billingPromptUrl": link("billingPromptUrl").map(String::from).unwrap_or_default(),
    })
}

fn revision<'a>(values: &Document, keys: impl Iterator<Item = &'a str>) -> String {
    let mut keys: Vec<_> = keys.collect();
    keys.sort_unstable();
    let selected: Document = keys
        .into_iter()
        .filter_map(|key| values.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect();
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::{Digest, Sha256};
    // The projection contains persisted BSON values under fixed setting names.
    STANDARD.encode(Sha256::digest(
        selected.to_vec().expect("valid setting BSON"),
    ))
}

fn write_state(values: &Document, mut out: api::state::Builder<'_>) {
    let mut section = out.reborrow().init_app_sources();
    section.set_revision(revision(
        values,
        ["appMarketUrl", "appUpdatesEnabled", "appIndexUrl"].into_iter(),
    ));
    section.set_app_market_url(text(values, "appMarketUrl", ""));
    section.set_app_updates_enabled(flag(values, "appUpdatesEnabled"));
    section.set_app_index_url(text(values, "appIndexUrl", ""));
    let mut section = out.reborrow().init_maintenance();
    section.set_revision(revision(
        values,
        ["adminAlert", "adminAlertTime", "adminAlertUrl"].into_iter(),
    ));
    section.set_admin_alert(text(values, "adminAlert", ""));
    section.set_admin_alert_time(date(values.get("adminAlertTime")));
    section.set_admin_alert_url(text(values, "adminAlertUrl", ""));
    let mut section = out.reborrow().init_networking();
    section.set_revision(revision(values, ["ipBlacklist"].into_iter()));
    section.set_ip_blacklist(text(values, "ipBlacklist", ""));
    let mut section = out.reborrow().init_personalization();
    section.set_revision(revision(
        values,
        [
            "serverTitle",
            "splashUrl",
            "signupDialog",
            "termsUrl",
            "privacyUrl",
            "whitelabelCustomLoginProviderName",
            "whitelabelHideSendFeedback",
            "whitelabelHideTroubleshooting",
            "whiteLabelHideAbout",
            "whitelabelUseServerTitleForHomeText",
        ]
        .into_iter(),
    ));
    section.set_server_title(text(values, "serverTitle", ""));
    section.set_splash_url(text(values, "splashUrl", ""));
    section.set_signup_dialog(text(values, "signupDialog", SIGNUP));
    section.set_terms_url(text(values, "termsUrl", ""));
    section.set_privacy_url(text(values, "privacyUrl", ""));
    section.set_whitelabel_custom_login_provider_name(text(
        values,
        "whitelabelCustomLoginProviderName",
        "",
    ));
    section.set_whitelabel_hide_send_feedback(flag(values, "whitelabelHideSendFeedback"));
    section.set_whitelabel_hide_troubleshooting(flag(values, "whitelabelHideTroubleshooting"));
    section.set_white_label_hide_about(flag(values, "whiteLabelHideAbout"));
    section.set_whitelabel_use_server_title_for_home_text(flag(
        values,
        "whitelabelUseServerTitleForHomeText",
    ));
    let mut section = out.reborrow().init_organization();
    section.set_revision(revision(
        values,
        ["organizationMembership", "organizationSettings"].into_iter(),
    ));
    section.set_email_enabled(flag(values, "organizationMembership.emailToken.enabled"));
    section.set_email_domain(text(
        values,
        "organizationMembership.emailToken.domain",
        "example.com",
    ));
    section.set_google_enabled(flag(values, "organizationMembership.google.enabled"));
    section.set_google_domain(text(
        values,
        "organizationMembership.google.domain",
        "example.com",
    ));
    section.set_ldap_enabled(flag(values, "organizationMembership.ldap.enabled"));
    section.set_saml_enabled(flag(values, "organizationMembership.saml.enabled"));
    section.set_oidc_enabled(flag(values, "organizationMembership.oidc.enabled"));
    section.set_disallow_guests(flag(values, "organizationSettings.disallowGuests"));
    section.set_share_contacts(flag(values, "organizationSettings.shareContacts"));
    let mut section = out.reborrow().init_hosting_management();
    section.set_revision(revision(
        values,
        [
            "quotaEnabled",
            "quotaLdapAttribute",
            "billingPromptUrl",
            "quotaLdapEnabled",
        ]
        .into_iter(),
    ));
    section.set_quota_enabled(flag(values, "quotaEnabled"));
    section.set_quota_ldap_attribute(text(values, "quotaLdapAttribute", "quota"));
    section.set_billing_prompt_url(text(values, "billingPromptUrl", ""));
    let mut section = out.reborrow().init_providers();
    section.set_email_token(flag(values, "emailToken"));
    section.set_google(flag(values, "google"));
    section.set_ldap(flag(values, "ldap"));
    section.set_saml(flag(values, "saml"));
    section.set_oidc(flag(values, "oidc"));
    out.set_logo_url(logo_url(values));
    out.set_default_ip_blacklist(super::schema::PRIVATE_NETWORKS);
}

#[cfg(test)]
mod tests {
    use super::*;
    const WILDCARD: &str = "ss-*.example.test:8443";
    fn origin() -> reqwest::Url {
        "https://shell.example.test:8443".parse().unwrap()
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn admin_configuration_rejects_stale_section_and_counts_live_sessions() {
        let (_dir, _process, repo) = super::super::test_replica::fixture().await;
        let admin = repo
            .login_with_dev_account("Alice", true, None)
            .await
            .unwrap()
            .token;
        let key = "adminAlert";
        let original = repo.configuration_values(vec![key]).await.unwrap();
        let expected = revision(&original, [key].into_iter());
        repo.save_configuration(&admin, doc! {key:"first"}, &expected)
            .await
            .unwrap();
        assert!(repo
            .save_configuration(&admin, doc! {key:"second"}, &expected)
            .await
            .is_err());
        assert_eq!(
            repo.configuration_values(vec![key])
                .await
                .unwrap()
                .get_str(key)
                .unwrap(),
            "first"
        );
        let sessions = repo.db.collection::<Document>("sessions");
        let future = DateTime::now().timestamp_millis() + 60000;
        sessions.insert_many([
            doc!{"_id":"legacy","userId":"legacy","grainId":"legacy"},
            doc!{"_id":"live","userId":"live","grainId":"live","rustShellSession":true,"rustShellLeaseExpires":future},
            doc!{"_id":"expired","userId":"expired","grainId":"expired","rustShellSession":true,"rustShellLeaseExpires":0},
            doc!{"_id":"closing","userId":"closing","grainId":"closing","rustPowerboxClosing":true},
            doc!{"_id":"denied","userId":"denied","grainId":"denied","denied":true}
        ]).await.unwrap();
        let (counts, _) = repo.monitor_status(&admin).await.unwrap();
        assert_eq!((counts.users, counts.grains), (2., 2.));
        let tokens = repo.db.collection::<Document>("apiTokens");
        tokens
            .insert_many(
                (0..103).map(
                    |i| doc! {"_id":format!("network-{i:03}"),"frontendRef":{"ipInterface":{} }},
                ),
            )
            .await
            .unwrap();
        let (first, after) = repo.resource_grants_page(&admin, "").await.unwrap();
        let (last, end) = repo.resource_grants_page(&admin, &after).await.unwrap();
        assert_eq!((first.len(), last.len()), (100, 3));
        assert!(first.last().unwrap().id < last[0].id && end.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn configuration_pushes_public_and_viewer_changes() {
        use std::time::Duration;
        use tokio::time::timeout;

        let (_dir, _process, repo) = super::super::test_replica::fixture().await;
        let token = repo
            .login_with_dev_account("Alice", true, None)
            .await
            .unwrap()
            .token;
        let users = repo.db.collection::<Document>("users");
        let id = repo.authorize(&token).await.unwrap().account_id;
        users
            .update_one(
                doc! {"_id": &id},
                doc! {"$set": {"hasCompletedSignup":false}},
            )
            .await
            .unwrap();
        let mut public = repo.public_configuration();
        let mut viewer = repo.root_watch();
        timeout(Duration::from_secs(10), async {
            public.wait_for(|v| v.is_object()).await.unwrap();
            let before = viewer.root_snapshot(&repo, &token, None).await.unwrap();
            repo.db
                .collection::<Document>("settings")
                .insert_one(doc! {"_id":"termsUrl", "value":"https://example.org/terms"})
                .await
                .unwrap();
            {
                let settings = public
                    .wait_for(|v| v["termsUrl"] == "https://example.org/terms")
                    .await
                    .unwrap();
                assert!(settings.get("needsPolicyAgreement").is_none());
                assert!(settings.get("accountExpires").is_none());
            }
            let changed = viewer
                .root_snapshot(&repo, &token, Some(&before.version))
                .await
                .unwrap();
            let settings: Value = serde_json::from_str(&changed.configuration).unwrap();
            assert_eq!(settings["needsPolicyAgreement"], true);
            users
                .update_one(
                    doc! {"_id": &id},
                    doc! {"$set": {"hasCompletedSignup":true}},
                )
                .await
                .unwrap();
            let agreed = viewer
                .root_snapshot(&repo, &token, Some(&changed.version))
                .await
                .unwrap();
            let settings: Value = serde_json::from_str(&agreed.configuration).unwrap();
            assert_eq!(settings["needsPolicyAgreement"], false);
            assert!(!public.has_changed().unwrap());
        })
        .await
        .unwrap();
    }

    #[test]
    fn prepares_legacy_date_and_validates_network_ranges() {
        let mut values = doc! {"adminAlertTime":"2026-12-03T12:34:56.007Z"};
        prepare(&mut values, &origin(), WILDCARD).unwrap();
        assert_eq!(
            date(values.get("adminAlertTime")),
            "2026-12-03T12:34:56.007Z"
        );
        values.insert("adminAlertTime", "");
        prepare(&mut values, &origin(), WILDCARD).unwrap();
        assert_eq!(values.get("adminAlertTime"), Some(&Bson::Null));
        for bad in ["::1/129", "10.0.0.0/33", "ignore me", "::1/", ""] {
            let result = prepare(&mut doc! {"ipBlacklist":bad}, &origin(), WILDCARD);
            assert_eq!(result.is_ok(), bad.is_empty(), "{bad}");
        }
        prepare(
            &mut doc! {"ipBlacklist":super::super::schema::PRIVATE_NETWORKS},
            &origin(),
            WILDCARD,
        )
        .unwrap();
        assert!(prepare(&mut doc! {"adminAlertTime":"tomorrow"}, &origin(), WILDCARD).is_err());
    }

    #[test]
    fn old_personalization_settings_are_filtered_before_publication() {
        let values = doc! {
            "logoUrl":"https://elsewhere.test/logo", "whitelabelCustomLogoAssetId":"a/b",
            "serverTitle":"Example", "smtpConfig":{"password":"private"},"ipBlacklist":"127.0.0.1",
            "splashUrl":"https://ss-invalid.example.test.evil.test:8443/",
            "termsUrl":"javascript:void(0)", "privacyUrl":"/privacy",
            "billingPromptUrl":"https://billing.example.test/", "adminAlertUrl":"/status?app=$APPNAME",
        };
        let public = public_configuration(&values, &origin(), WILDCARD);
        assert!(public.get("ipBlacklist").is_none() && public.get("smtpConfig").is_none());
        assert_eq!(public["splashUrl"], "");
        assert_eq!(public["termsUrl"], "");
        assert_eq!(public["logoUrl"], "/image-assets/a%2Fb");
        assert_eq!(
            public["privacyUrl"],
            "https://shell.example.test:8443/privacy"
        );
        assert_eq!(
            public["adminAlertUrl"],
            "https://shell.example.test:8443/status?app=$APPNAME"
        );
        assert_eq!(public["billingPromptUrl"], "https://billing.example.test/");
        assert_eq!(public["signupDialog"], SIGNUP);
    }

    #[test]
    fn splash_checks_scheme_credentials_host_label_and_port() {
        for value in [
            "https://ss-welcome.example.test/",
            "http://ss-welcome.example.test:8443/",
            "https://ss-welcome.sub.example.test:8443/",
            "https://user@ss-welcome.example.test:8443/",
            "https://shell.example.test:8443/",
            "https://ss-.example.test:8443/",
        ] {
            assert!(
                prepare(&mut doc! {"splashUrl":value}, &origin(), WILDCARD).is_err(),
                "{value}"
            );
        }
        prepare(
            &mut doc! {"splashUrl":"https://ss-welcome.example.test:8443/"},
            &origin(),
            WILDCARD,
        )
        .unwrap();
    }

    #[test]
    fn nested_membership_and_disabled_providers_survive_readback() {
        let values = doc! {"organizationMembership":{"emailToken":{"enabled":true,"domain":"members.test"},"oidc":{"enabled":true}},
        "organizationSettings":{"shareContacts":true}, "emailToken":true, "oidc":false,
        "quotaEnabled":true, "adminAlertTime":DateTime::from_millis(0)};
        let mut message = capnp::message::Builder::new_default();
        let state = message.init_root::<api::state::Builder>();
        write_state(&values, state);
        let state = message.get_root_as_reader::<api::state::Reader>().unwrap();
        let org = state.get_organization().unwrap();
        assert!(org.get_email_enabled() && org.get_oidc_enabled() && org.get_share_contacts());
        assert_eq!(
            org.get_email_domain().unwrap().to_str().unwrap(),
            "members.test"
        );
        assert!(!state.get_providers().unwrap().get_oidc());
        assert_eq!(
            state
                .get_maintenance()
                .unwrap()
                .get_admin_alert_time()
                .unwrap()
                .to_str()
                .unwrap(),
            "1970-01-01T00:00:00.000Z"
        );
        assert_eq!(
            state
                .get_hosting_management()
                .unwrap()
                .get_quota_ldap_attribute()
                .unwrap()
                .to_str()
                .unwrap(),
            "quota"
        );
    }
}
