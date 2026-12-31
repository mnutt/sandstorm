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
impl StorageFailure {
    pub(super) fn is_retryable_cleanup(&self) -> bool {
        use mongodb::error::ErrorKind;
        self.kind != StorageFailureKind::Operation
            || self.source.contains_label("RetryableWriteError")
            || matches!(
                self.source.kind.as_ref(),
                ErrorKind::Io(_)
                    | ErrorKind::ServerSelection { .. }
                    | ErrorKind::ConnectionPoolCleared { .. }
                    | ErrorKind::DnsResolve { .. }
            )
    }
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

// Concurrent transactional upserts can collide on a unique key before either
// transaction sees the new record. A duplicate key aborts the transaction.
pub(super) fn duplicate_key(source: &DriverError) -> bool {
    use mongodb::error::{ErrorKind, WriteFailure};
    match source.kind.as_ref() {
        ErrorKind::Command(e) => e.code == 11000,
        ErrorKind::Write(WriteFailure::WriteError(e)) => e.code == 11000,
        _ => false,
    }
}

pub(super) fn upsert_error(operation: &'static str) -> impl FnOnce(DriverError) -> super::Error {
    move |source| {
        let duplicate = duplicate_key(&source);
        let mut error = storage_error(operation)(source);
        if let super::Error::Storage(failure) = &mut error {
            if duplicate && failure.kind == StorageFailureKind::Operation {
                failure.kind = StorageFailureKind::TransactionAborted;
            }
        }
        error
    }
}
