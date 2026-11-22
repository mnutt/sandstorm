//! Package projections only. Downloading, verification, and grain upgrades retain their
//! existing installer owner; viewing progress needs neither that owner nor polling.
use super::{
    error::storage_error,
    grain_policy::credential_in_organization,
    presentation::{at, string, truth},
    sessions::Account,
    unavailable, Error, Repository,
};
use crate::read_model::{InstallCatalog, InstallPermissions, InstallUpdate, InstallationState};
use mongodb::bson::{doc, Bson, Document};
use std::{collections::HashMap, time::Duration};

pub(super) fn validate_package_id(id: &str) -> Result<(), Error> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(Error::Invalid("Invalid package ID."));
    }
    Ok(())
}
fn number(value: Option<&Bson>) -> Option<f64> {
    match value {
        Some(Bson::Int32(n)) => Some(f64::from(*n)),
        Some(Bson::Int64(n)) => Some(*n as f64),
        Some(Bson::Double(n)) if n.is_finite() => Some(*n),
        _ => None,
    }
}
// Match the installer's JavaScript String.slice display limits (UTF-16 units),
// rather than imposing a shorter UTF-8 byte limit on non-ASCII app names.
fn display_text(document: &Document, path: &str, limit: usize) -> String {
    String::from_utf16_lossy(
        &string(document, path)
            .encode_utf16()
            .take(limit)
            .collect::<Vec<_>>(),
    )
}
fn http_url(value: &str) -> Result<String, Error> {
    let url = reqwest::Url::parse(value).map_err(|_| Error::Invalid("Invalid package URL."))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid("Invalid package URL."));
    }
    Ok(url.into())
}
impl Repository {
    async fn install_permissions(&self, account: &Account) -> Result<InstallPermissions, Error> {
        let user = &account.user;
        let is_account = string(user, "type") == "account";
        let demo = truth(user.get("expires"));
        let mut eligible = self.allow_uninvited || truth(user.get("signupKey"));
        if is_account && !demo && !eligible {
            if let Some(membership) = self
                .find("settings", doc! {"_id":"organizationMembership"})
                .await?
            {
                if let Some(membership) = membership.get("value").and_then(Bson::as_document) {
                    let ids: Vec<_> = user
                        .get_array("loginCredentials")
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Bson::as_document)
                        .map(|row| string(row, "id"))
                        .collect();
                    let credentials = self
                        .aggregate("users", vec![doc! {"$match":{"_id":{"$in":ids}}}])
                        .await?;
                    eligible = credentials
                        .iter()
                        .any(|credential| credential_in_organization(membership, credential));
                }
            }
        }
        let signed_up = is_account && !demo && eligible;
        let can_install = is_account && (demo || eligible);
        let upload_reason = if !signed_up {
            "Only invited, non-demo accounts can upload apps."
        } else if self.allow_uninvited
            && (string(user, "plan").is_empty() || string(user, "plan") == "free")
        {
            "Only paid accounts can upload custom apps on this server."
        } else {
            ""
        };
        Ok(InstallPermissions {
            can_install,
            can_upload: upload_reason.is_empty(),
            install_reason: if can_install { "" } else { "Your account needs an invitation before you can install apps. Ask the server administrator to grant you access." }.into(),
            upload_reason: upload_reason.into(),
        })
    }
    async fn install_url_setting(&self, id: &str, default: &str) -> Result<String, Error> {
        let record = self.find("settings", doc! {"_id":id}).await?;
        let value = record
            .as_ref()
            .map(|row| string(row, "value"))
            .unwrap_or_default();
        http_url(if value.is_empty() { default } else { &value })
    }
    pub async fn install_catalog(&self, token: &str) -> Result<InstallCatalog, Error> {
        let account = self.authorize(token).await?;
        let permissions = self.install_permissions(&account).await?;
        let market_url = self
            .install_url_setting("appMarketUrl", "https://apps.sandstorm.io")
            .await?;
        let index = self
            .install_url_setting("appIndexUrl", "https://app-index.sandstorm.io")
            .await?;
        let actions = self
            .aggregate(
                "userActions",
                vec![
                    doc! {"$match":{"userId":&account.account_id}},
                    doc! {"$project":{"appId":1,"appVersion":1}},
                ],
            )
            .await?;
        let mut versions = HashMap::<String, f64>::new();
        for action in actions {
            if let Some(version) = number(action.get("appVersion")) {
                versions
                    .entry(string(&action, "appId"))
                    .and_modify(|old| *old = old.max(version))
                    .or_insert(version);
            }
        }
        let rows = self
            .aggregate(
                "appIndex",
                vec![doc! {"$match":{"_id":{"$in":versions.keys().collect::<Vec<_>>()}}}],
            )
            .await?;
        let mut updates = Vec::new();
        for row in rows {
            if number(row.get("versionNumber"))
                .zip(versions.get(&string(&row, "_id")))
                .is_some_and(|(version, old)| version > *old)
            {
                let package_id = string(&row, "packageId");
                updates.push(InstallUpdate {
                    url: http_url(&format!(
                        "{}/packages/{package_id}",
                        index.trim_end_matches('/')
                    ))?,
                    package_id,
                    title: display_text(&row, "name", 256),
                    version: display_text(&row, "version", 256),
                });
            }
        }
        self.authorize(token).await?;
        Ok(InstallCatalog {
            permissions,
            market_url,
            updates,
        })
    }
    pub async fn installation_state(
        &self,
        token: &str,
        id: &str,
    ) -> Result<InstallationState, Error> {
        validate_package_id(id)?;
        let account = self.authorize(token).await?;
        let permissions = self.install_permissions(&account).await?;
        let package = self.find("packages", doc! {"_id":id}).await?;
        let mut state = InstallationState {
            permissions,
            package_id: id.into(),
            status: "missing".into(),
            progress: 0.0,
            error: String::new(),
            app_id: String::new(),
            title: String::new(),
            description: String::new(),
            version: String::new(),
            fingerprint: String::new(),
            icon_src: String::new(),
            installed: false,
            newer_installed: false,
            older_grains: 0,
        };
        if let Some(package) = package {
            state.status = string(&package, "status");
            state.app_id = string(&package, "appId");
            state.progress = number(package.get("progress")).unwrap_or(0.0);
            state.error = display_text(&package, "error", 1024);
            state.title = display_text(&package, "manifest.appTitle.defaultText", 256);
            state.description = display_text(
                &package,
                "manifest.metadata.shortDescription.defaultText",
                256,
            );
            state.version = display_text(&package, "manifest.appMarketingVersion.defaultText", 256);
            state.fingerprint = display_text(&package, "authorPgpKeyFingerprint", 256);
            if package.get_document("manifest").is_ok() {
                state.icon_src = self.package_icon(Some(&package), true);
            }
            let actions = self
                .aggregate(
                    "userActions",
                    vec![doc! {"$match":{"userId":&account.account_id,"appId":&state.app_id}}],
                )
                .await?;
            state.installed = actions.iter().any(|row| string(row, "packageId") == id);
            let version = number(at(&package, "manifest.appVersion"));
            state.newer_installed = actions.iter().any(|row| {
                number(row.get("appVersion"))
                    .zip(version)
                    .is_some_and(|(a, b)| a > b)
            });
            if let Some(version) = version {
                let count = self.db.collection::<Document>("grains").count_documents(doc! {
                    "userId":&account.account_id,"appId":&state.app_id,"appVersion":{"$lte":version},"packageId":{"$ne":id}
                }).await.map_err(storage_error("installations.older_grains"))?;
                state.older_grains = count.try_into().unwrap_or(u32::MAX);
            }
        }
        self.authorize(token).await?;
        Ok(state)
    }
    pub async fn watch_installation(
        &self,
        token: &str,
        id: &str,
        after: Option<&InstallationState>,
    ) -> Result<InstallationState, Error> {
        let mut changes = self.installation_changes.subscribe();
        loop {
            let observed = *changes.borrow_and_update();
            if !observed.ready {
                return Err(unavailable());
            }
            let state = self.installation_state(token, id).await?;
            if !changes.borrow().ready {
                return Err(unavailable());
            }
            if changes.borrow().epoch != observed.epoch {
                continue;
            }
            if after != Some(&state) {
                return Ok(state);
            }
            loop {
                tokio::select! {
                    result = changes.changed() => {result.map_err(|_| unavailable())?;break;}
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {self.authorize(token).await?;}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_limits_match_javascript_without_shortening_unicode_names() {
        let title = "é".repeat(256);
        assert_eq!(display_text(&doc! {"title":&title}, "title", 256), title);
        let title = "🌀".repeat(128);
        assert_eq!(display_text(&doc! {"title":&title}, "title", 256), title);
    }
}
