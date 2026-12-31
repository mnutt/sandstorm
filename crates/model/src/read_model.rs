use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct AppAction {
    #[serde(default)]
    pub development: bool,
    #[serde(default, rename = "grainCount")]
    pub grain_count: u32,
    #[serde(default, rename = "shortDescription")]
    pub short_description: String,
    #[serde(default)]
    pub version: String,
    pub key: String,
    pub title: String,
    #[serde(default, rename = "nounPhrase")]
    pub noun_phrase: String,
    #[serde(rename = "appTitle")]
    pub app_title: String,
    #[serde(default, rename = "appId")]
    pub app_id: String,
    #[serde(default, rename = "iconSrc")]
    pub icon_src: String,
    #[serde(default, rename = "lastUsed")]
    pub last_used: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct AppList {
    pub actions: Vec<AppAction>,
    pub limited: bool,
}

pub struct AppCatalog {
    pub page: AppList,
    pub most_used: Vec<AppAction>,
    pub total: u32,
}

// Rank the entire account by lightweight summaries. Only selected IDs need
// package metadata for a catalog tile.
pub struct AppSummary {
    pub id: String,
    pub title: String,
    pub grain_count: u32,
    pub development: bool,
}

pub struct CatalogSelection {
    pub page: Vec<String>,
    pub most_used: Vec<String>,
    pub total: u32,
    pub limited: bool,
}
impl CatalogSelection {
    pub fn new(mut apps: Vec<AppSummary>, page: u32, search: &str) -> Self {
        apps.sort_by_cached_key(|app| (!app.development, app.title.to_lowercase(), app.id.clone()));
        let mut used: Vec<_> = apps
            .iter()
            .filter(|app| !app.development && app.grain_count > 0)
            .collect();
        used.sort_by_key(|app| std::cmp::Reverse(app.grain_count));
        let most_used = used.into_iter().take(6).map(|app| app.id.clone()).collect();
        let total = apps.len() as u32;
        let search = search.trim().to_lowercase();
        let mut matches = apps
            .into_iter()
            .filter(|app| app.title.to_lowercase().contains(&search))
            .skip((page as usize).saturating_mul(100));
        let page = matches.by_ref().take(100).map(|app| app.id).collect();
        Self {
            page,
            most_used,
            total,
            limited: matches.next().is_some(),
        }
    }

    pub fn populate(self, tiles: std::collections::HashMap<String, AppAction>) -> AppCatalog {
        let rows = |ids: Vec<String>| {
            ids.into_iter()
                .filter_map(|id| tiles.get(&id).cloned())
                .collect()
        };
        AppCatalog {
            page: AppList {
                actions: rows(self.page),
                limited: self.limited,
            },
            most_used: rows(self.most_used),
            total: self.total,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
    #[serde(default, rename = "senderPictureUrl")]
    pub sender_picture_url: String,
    #[serde(default, rename = "nativeAction")]
    pub native_action: String,
    #[serde(default, rename = "nativePath")]
    pub native_path: String,
    pub key: String,
    pub title: String,
    pub body: String,
    pub href: String,
    pub unread: bool,
    pub ongoing: bool,
    pub timestamp: String,
    #[serde(default, rename = "senderName")]
    pub sender_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Grain {
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default, rename = "appId")]
    pub app_id: String,
    pub key: String,
    pub title: String,
    #[serde(default, rename = "ownerTitle")]
    pub owner_title: String,
    #[serde(default, rename = "iconSrc")]
    pub icon_src: String,
    pub href: String,
    pub owned: bool,
    #[serde(rename = "lastUsed")]
    pub last_used: String,
    #[serde(default, rename = "appTitle")]
    pub app_title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Snapshot {
    #[serde(default)]
    pub configuration: String,
    #[serde(default, rename = "isAdmin")]
    pub is_admin: bool,
    #[serde(default, rename = "appsVersion")]
    pub apps_version: String,
    #[serde(default, rename = "accountPictureUrl")]
    pub account_picture_url: String,
    #[serde(default, rename = "profileVersion")]
    pub profile_version: String,
    #[serde(default, rename = "grainPage")]
    pub grain_page: u32,
    #[serde(default, rename = "notificationPage")]
    pub notification_page: u32,
    #[serde(default, rename = "hasUnread")]
    pub has_unread: bool,
    #[serde(default)]
    pub grains: Vec<Grain>,
    #[serde(default, rename = "grainsLimited")]
    pub grains_limited: bool,
    pub version: String,
    pub entries: Vec<Entry>,
    pub total: u32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GrainSort {
    #[default]
    Recent,
    Title,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ownership {
    #[default]
    All,
    Owned,
    Shared,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrainQuery {
    pub search: String,
    pub app_id: String,
    pub sort: GrainSort,
    pub ownership: Ownership,
    pub trash: bool,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Pages {
    pub grains: u32,
    pub notifications: u32,
    #[serde(
        default,
        rename = "unreadOnly",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub unread_only: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub name: String,
    pub key: String,
    pub picture_url: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionInfo {
    pub account: AccountInfo,
    pub expires: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub handle: String,
    pub pronoun: String,
    #[serde(default)]
    pub picture_url: String,
    pub version: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProfileEdit {
    #[serde(skip)]
    pub expected_version: String,
    pub name: String,
    pub handle: String,
    pub pronoun: String,
}

#[derive(Debug, Deserialize)]
pub struct ReferralPerson {
    pub name: String,
    #[serde(rename = "pictureUrl")]
    pub picture_url: String,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
pub enum NotificationDetails {
    #[serde(rename = "stats")]
    Statistics {
        enabled: Option<bool>,
        sample: String,
    },
    #[serde(rename = "referrals")]
    Referrals {
        enabled: bool,
        pending: Vec<ReferralPerson>,
        completed: Vec<ReferralPerson>,
    },
    #[serde(rename = "identity")]
    Identity,
}

#[derive(Debug, Deserialize)]
pub struct Statistics {
    pub enabled: Option<bool>,
    pub sample: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GrainState {
    Active,
    Trashed,
    OwnerTrashed,
    Unavailable,
}

#[derive(Deserialize)]
pub struct GrainStatus {
    pub state: GrainState,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GrainTitles {
    pub title: String,
    pub owner_title: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstallPermissions {
    pub can_install: bool,
    pub can_upload: bool,
    pub install_reason: String,
    pub upload_reason: String,
}
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstallUpdate {
    pub package_id: String,
    pub title: String,
    pub version: String,
    pub url: String,
}
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstallCatalog {
    pub permissions: InstallPermissions,
    pub market_url: String,
    pub updates: Vec<InstallUpdate>,
}
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InstallationState {
    pub permissions: InstallPermissions,
    pub package_id: String,
    pub status: String,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub icon_src: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub newer_installed: bool,
    #[serde(default)]
    pub older_grains: u32,
    #[serde(default)]
    pub newer_grains: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountSettings {
    #[serde(default)]
    pub ldap_enabled: bool,
    #[serde(default)]
    pub can_invite: bool,
    #[serde(default)]
    pub can_delete_own_account: bool,
    pub email_enabled: bool,
    pub github_enabled: bool,
    pub google_enabled: bool,
    pub oidc_enabled: bool,
    pub saml_enabled: bool,
    pub emails: Vec<AccountEmail>,
    pub credentials: Vec<AccountCredential>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct AccountEmail {
    pub email: String,
    pub verified: bool,
    #[serde(default)]
    pub primary: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountCredential {
    pub id: String,
    pub service: String,
    pub name: String,
    pub picture_url: String,
    pub login: bool,
}

/// Public login-method flags; never includes provider credentials or configuration.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct LoginOptions {
    pub email: bool,
    pub dev: bool,
    pub ldap: bool,
    pub github: bool,
    pub google: bool,
    pub oidc: bool,
    pub saml: bool,
}
