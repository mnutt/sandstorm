//! Schemas owned by the Rust shell. Legacy collections retain explicit projections.
use mongodb::bson::{Bson, DateTime};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupState {
    Preparing,
    Ready,
    AwaitingUpload,
    Receiving,
    Uploaded,
    Restoring,
    Cleanup,
}
impl From<BackupState> for Bson {
    fn from(state: BackupState) -> Self {
        Self::String(
            match state {
                BackupState::Preparing => "preparing",
                BackupState::Ready => "ready",
                BackupState::AwaitingUpload => "awaitingUpload",
                BackupState::Receiving => "receiving",
                BackupState::Uploaded => "uploaded",
                BackupState::Restoring => "restoring",
                BackupState::Cleanup => "cleanup",
            }
            .into(),
        )
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupRecord {
    #[serde(rename = "_id")]
    pub id: String,
    pub account_id: String,
    pub state: BackupState,
    pub expires: DateTime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grain_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_grain_id: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct DownloadRecord {
    pub name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RestoreTarget {
    pub account_id: String,
    pub restore_grain_id: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GrainDeletionRecord {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub created: DateTime,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{deserialize_from_document, doc, serialize_to_document};
    #[test]
    fn owned_records_reject_missing_authority_and_unknown_states() {
        let row = doc! {"_id":"backup", "accountId":"owner", "state":"restoring", "expires":DateTime::now()};
        let parsed: BackupRecord = deserialize_from_document(row.clone()).unwrap();
        assert_eq!(parsed.state, BackupState::Restoring);
        assert_eq!(serialize_to_document(&parsed).unwrap(), row);
        for key in ["_id", "accountId", "state", "expires"] {
            let mut bad = row.clone();
            bad.remove(key);
            assert!(deserialize_from_document::<BackupRecord>(bad).is_err());
        }
        let mut bad = row;
        bad.insert("state", "typo");
        assert!(deserialize_from_document::<BackupRecord>(bad).is_err());
        assert!(
            deserialize_from_document::<RestoreTarget>(doc! {"restoreGrainId":"target"}).is_err()
        );
        assert!(deserialize_from_document::<GrainDeletionRecord>(
            doc! {"_id":"target","created":DateTime::now()}
        )
        .is_err());
        assert!(deserialize_from_document::<DownloadRecord>(doc! {}).is_err());
    }
}
