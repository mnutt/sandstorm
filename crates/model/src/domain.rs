//! Application values shared by storage and backend adapters.
pub struct BackupPlan {
    pub id: String,
    pub grain_id: String,
    pub owner_id: String,
    pub source: BackupSource,
    pub info: BackupInfo,
}
#[derive(PartialEq)]
pub struct BackupSource {
    pub package_id: Option<String>,
    pub version: u32,
    pub generation: u32,
    pub dev_mount: Option<bson::Document>,
}

pub struct BackupInfo {
    pub app_id: String,
    pub app_version: u32,
    pub title: String,
    pub owner_identity_id: String,
    pub users: Vec<BackupUser>,
}
pub struct BackupUser {
    pub identity_id: String,
    pub credentials: Vec<String>,
    pub name: String,
    pub translations: Vec<(String, String)>,
    pub handle: String,
    pub pronouns: String,
}

pub struct RestorePlan {
    pub id: String,
    pub owner_id: String,
    pub grain_id: String,
}
#[derive(Clone, Debug)]
pub struct PendingGrainDeletion {
    pub grain_id: String,
    pub owner_id: String,
}

/// Metadata returned only after the backend verifies and unpacks an SPK.
pub struct VerifiedPackage {
    pub id: String,
    pub app_id: String,
    pub manifest: Vec<u8>,
    pub fingerprint: String,
}

/// Changes authority on an already-linked credential; never creates a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialChange {
    Unlink,
    SetLoginAllowed(bool),
}

/// Private provider-verification result. Never accepted as browser RPC input.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifiedCredential {
    pub account_id: String,
    pub id: String,
    pub allow_login: bool,
    pub profile: CredentialProfile,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialProfile {
    pub name: String,
    pub handle: String,
    pub pronoun: String,
    pub identicon: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
}

/// SMTP secrets stay inside the application/storage boundary, never browser projections.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MailSettings {
    pub hostname: String,
    pub port: u16,
    pub secure: Option<bool>,
    pub ca_pem: String,
    pub username: String,
    pub password: String,
    pub return_address: String,
    pub server_title: String,
}
pub struct VerificationEmail {
    pub credential_id: String,
    pub account_key: Option<String>,
    pub digest: String,
    pub settings: MailSettings,
}

#[derive(serde::Deserialize, PartialEq, Eq)]
pub struct Command {
    #[serde(default, alias = "args")]
    pub argv: Vec<String>,
    #[serde(rename = "deprecatedExecutablePath", alias = "executablePath", default)]
    pub executable: String,
    #[serde(default)]
    pub environ: Vec<Environment>,
}
impl Command {
    pub fn read(row: &bson::Document) -> Result<Self, bson::error::Error> {
        let mut row = row.clone();
        // Some classic manifests contain both names. The modern field takes precedence.
        for (old, new) in [
            ("args", "argv"),
            ("executablePath", "deprecatedExecutablePath"),
        ] {
            if row.contains_key(new) {
                row.remove(old);
            }
        }
        bson::deserialize_from_document(row)
    }
}

#[derive(serde::Deserialize, PartialEq, Eq)]
pub struct Environment {
    pub key: String,
    pub value: String,
}

#[derive(PartialEq, Eq)]
pub struct GrainStart {
    pub generation: u32,
    pub grain: String,
    pub owner: String,
    pub package: String,
    pub dev: bool,
    pub mount_proc: bool,
    pub command: Command,
}
