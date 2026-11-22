//! Preserve driver diagnostics without ever formatting documents or credentials.
use mongodb::error::{
    Error as DriverError, TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT,
};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageFailureKind {
    Operation,
    TransactionAborted,
    CommitUnknown,
}
#[derive(Clone)]
pub struct StorageFailure {
    pub operation: &'static str,
    pub kind: StorageFailureKind,
    source: Arc<DriverError>,
}
impl std::fmt::Debug for StorageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageFailure")
            .field("operation", &self.operation)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
impl PartialEq for StorageFailure {
    fn eq(&self, other: &Self) -> bool {
        self.operation == other.operation && Arc::ptr_eq(&self.source, &other.source)
    }
}
impl Eq for StorageFailure {}
impl std::fmt::Display for StorageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {:?}", self.operation, self.kind)
    }
}
impl std::error::Error for StorageFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}
pub(super) fn storage_error(operation: &'static str) -> impl FnOnce(DriverError) -> super::Error {
    move |source| {
        let kind = if source.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) {
            StorageFailureKind::CommitUnknown
        } else if source.contains_label(TRANSIENT_TRANSACTION_ERROR) {
            StorageFailureKind::TransactionAborted
        } else {
            StorageFailureKind::Operation
        };
        super::Error::Storage(StorageFailure {
            operation,
            kind,
            source: Arc::new(source),
        })
    }
}
