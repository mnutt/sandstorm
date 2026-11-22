//! Application values shared by storage and backend adapters.
pub struct BackupPlan {
    pub id: String,
    pub grain_id: String,
    pub owner_id: String,
    pub info: BackupInfo,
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
