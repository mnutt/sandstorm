//! Native writes share one authorization/transaction boundary. Touching the
//! linked session serializes against logout; updating the user serializes against
//! upstream token revocation and suspension. No mutation is automatically replayed.
use super::error::storage_error;
use super::presentation::string;
use super::sessions::Account;
use super::{denied, hash, Error, Repository};
use mongodb::{
    bson::{doc, DateTime, Document},
    options::{ReadConcern, ReturnDocument},
    ClientSession, Database,
};

/// Session issuance can collide with other tabs writing the same account.
/// Only a definite Mongo abort can repeat the transaction body.
pub(super) async fn retry_aborted<T, F: std::future::Future<Output = Result<T, Error>>>(
    mut issue: impl FnMut() -> F,
) -> Result<T, Error> {
    use std::time::Duration;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut delay = Duration::from_millis(5);
    loop {
        let result = issue().await;
        if !matches!(&result, Err(Error::Storage(e)) if e.kind == super::error::StorageFailureKind::TransactionAborted)
            || tokio::time::Instant::now() >= deadline
        {
            return result;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(100));
    }
}

/// A detached owner can retry idempotent cleanup even when Mongo could not confirm the last write.
pub(super) async fn retry_cleanup<T, F: std::future::Future<Output = Result<T, Error>>>(
    mut release: impl FnMut() -> F,
) -> Result<T, Error> {
    use std::time::Duration;
    let mut delay = Duration::from_millis(100);
    loop {
        match release().await {
            Err(Error::Storage(failure)) if failure.is_retryable_cleanup() => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
            }
            outcome => return outcome,
        }
    }
}

impl Repository {
    pub(super) async fn begin_write(&self, token: &str) -> Result<AuthorizedTransaction, Error> {
        self.begin_write_with_key(&hash(token)).await
    }

    pub(super) async fn begin_write_with_key(
        &self,
        key: &str,
    ) -> Result<AuthorizedTransaction, Error> {
        let mut transaction = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("writes.begin_write"))?;
        transaction
            .start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("writes.begin_write"))?;
        let authorization = async {
            let linked = self
                .db
                .collection::<Document>("rustShellLinkedSessions")
                .find_one_and_update(
                    doc! {"_id":key,"expires":{"$gt":DateTime::now().timestamp_millis()}},
                    doc! {"$inc":{"writeRevision":1}},
                )
                .return_document(ReturnDocument::After)
                .session(&mut transaction)
                .await
                .map_err(storage_error("writes.begin_write"))?
                .ok_or_else(denied)?;
            let user = self
                .db
                .collection::<Document>("users")
                .find_one(doc! {
                    "_id":string(&linked,"accountId"),"suspended":{"$exists":false},
                    "services.resume.loginTokens.hashedToken":string(&linked,"loginHash"),
                })
                .session(&mut transaction)
                .await
                .map_err(storage_error("writes.begin_write"))?
                .ok_or_else(denied)?;
            self.account_from_documents(&linked, user)
        }
        .await;
        match authorization {
            Ok(account) => Ok(AuthorizedTransaction {
                transaction,
                account,
                db: self.db.clone(),
            }),
            Err(error) => {
                // Release the link lock before responding to a rejected write.
                let _ = transaction.abort_transaction().await;
                Err(error)
            }
        }
    }
}

/// Owns authorization, driver session, and completion. Dropping an unfinished
/// value uses ClientSession's cancellation-safe abort-on-drop behavior.
/// No callback or external effect is ever replayed by this type.
pub(super) struct AuthorizedTransaction {
    transaction: ClientSession,
    account: Account,
    db: Database,
}
impl AuthorizedTransaction {
    pub fn parts(&mut self) -> (&mut ClientSession, &Account) {
        (&mut self.transaction, &self.account)
    }
    pub async fn abort<T>(mut self, outcome: Result<T, Error>) -> Result<T, Error> {
        let aborted = self
            .transaction
            .abort_transaction()
            .await
            .map_err(storage_error("transaction.abort"));
        match outcome {
            Err(error) => {
                if let Err(failure) = aborted {
                    eprintln!("Rust shell: abort failed: {failure:?}");
                }
                Err(error)
            }
            Ok(value) => {
                aborted?;
                Ok(value)
            }
        }
    }
    pub async fn finish<T>(mut self, outcome: Result<T, Error>) -> Result<T, Error> {
        let value = match outcome {
            Ok(value) => value,
            Err(error) => return self.abort(Err(error)).await,
        };
        // Serialize publication against account revocation, suspension, and other
        // native mutations even when this operation only changes other collections.
        let guard = async {
            self.db
                .collection::<Document>("users")
                .update_one(
                    doc! {"_id":&self.account.account_id},
                    doc! {"$inc":{"rustShellWriteRevision":1}},
                )
                .session(&mut self.transaction)
                .await
                .map_err(storage_error("transaction.authority"))?;
            if self.account.expires <= DateTime::now().timestamp_millis() {
                return Err(denied());
            }
            Ok(())
        }
        .await;
        if let Err(error) = guard {
            return self.abort(Err(error)).await;
        }
        // Retrying the *same commit* resolves an uncertain acknowledgement. It
        // does not rerun the transaction body or any backend operation. A second
        // unknown result is surfaced with its label intact for reconciliation.
        commit_once_more_if_unknown(&mut self.transaction).await?;
        Ok(value)
    }
}
pub(super) async fn commit_once_more_if_unknown(tx: &mut ClientSession) -> Result<(), Error> {
    match tx.commit_transaction().await {
        Err(error) if error.contains_label(mongodb::error::UNKNOWN_TRANSACTION_COMMIT_RESULT) => tx
            .commit_transaction()
            .await
            .map_err(storage_error("transaction.commit")),
        result => result.map_err(storage_error("transaction.commit")),
    }
}
