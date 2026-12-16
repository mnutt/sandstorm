//! Public error mapping lives at the application boundary, outside adapters.
use axum::http::StatusCode;
pub type Error = (StatusCode, String);

impl From<crate::repository::Error> for Error {
    fn from(error: crate::repository::Error) -> Self {
        let status = match &error {
            crate::repository::Error::BackupUnavailable
            | crate::repository::Error::AppNotInstalled
            | crate::repository::Error::DevAppNotMounted
            | crate::repository::Error::GrainUnavailable
            | crate::repository::Error::NotFound => StatusCode::NOT_FOUND,
            crate::repository::Error::RestoreQuotaExceeded => StatusCode::PAYMENT_REQUIRED,
            crate::repository::Error::PackageUploadForbidden
            | crate::repository::Error::PackageSourceForbidden
            | crate::repository::Error::InstallInvitationRequired
            | crate::repository::Error::RestoreInvitationRequired
            | crate::repository::Error::BackupOwnerRequired
            | crate::repository::Error::GuestAccessDisabled
            | crate::repository::Error::SharedLinkUnavailable
            | crate::repository::Error::GrantNotEditable
            | crate::repository::Error::GrainOwnerRequired
            | crate::repository::Error::InvalidEmailCode
            | crate::repository::Error::CredentialNotOwned
            | crate::repository::Error::OrganizationMembershipRequired
            | crate::repository::Error::OrganizationDeletionDenied
            | crate::repository::Error::AdminRequired
            | crate::repository::Error::Forbidden => StatusCode::FORBIDDEN,
            crate::repository::Error::GrainNotTrashed | crate::repository::Error::GrantChanged => {
                StatusCode::CONFLICT
            }
            crate::repository::Error::Invalid(_) => StatusCode::BAD_REQUEST,
            crate::repository::Error::Unauthorized => StatusCode::UNAUTHORIZED,
            crate::repository::Error::ResumeQuotaRefresh(_)
            | crate::repository::Error::Storage(_)
            | crate::repository::Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        if let crate::repository::Error::Storage(failure) = &error {
            eprintln!("Rust shell storage: {failure}");
        }
        (status, error.to_string())
    }
}

impl From<crate::backend::Error> for Error {
    fn from(error: crate::backend::Error) -> Self {
        let status = match &error {
            crate::backend::Error::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            crate::backend::Error::Uncertain { .. } => StatusCode::BAD_GATEWAY,
            crate::backend::Error::InvalidArchive(_) => StatusCode::BAD_REQUEST,
        };
        eprintln!("Rust shell backend: {error}");
        (status, error.to_string())
    }
}
impl From<crate::cleanup::Error> for Error {
    fn from(error: crate::cleanup::Error) -> Self {
        match error {
            crate::cleanup::Error::Storage(e) => e.into(),
            crate::cleanup::Error::Backend(e) => e.into(),
            crate::cleanup::Error::Busy => crate::backend::unavailable().into(),
        }
    }
}
