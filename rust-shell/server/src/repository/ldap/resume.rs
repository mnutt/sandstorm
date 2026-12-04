//! Refresh a stale owner quota between two fully authorized launch attempts.
use super::{quota_email, storage_error, Document, Error, Repository};
use crate::repository::{api_tokens::ApiOpenError, writes};
use mongodb::bson::{doc, DateTime};
use std::{
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
};

pub(in crate::repository) fn quota_recent(user: &Document) -> bool {
    user.get_datetime("rustLdapQuotaCheckedAt")
        .is_ok_and(|when| {
            (0..60_000).contains(
                &(DateTime::now()
                    .timestamp_millis()
                    .saturating_sub(when.timestamp_millis())),
            )
        })
}

pub(in crate::repository) trait ResumeError: From<Error> {
    fn stale_quota(&self) -> Option<&str>;
}
impl ResumeError for Error {
    fn stale_quota(&self) -> Option<&str> {
        if let Error::ResumeQuotaRefresh(owner) = self {
            Some(owner)
        } else {
            None
        }
    }
}
impl ResumeError for ApiOpenError {
    fn stale_quota(&self) -> Option<&str> {
        if let Self::Repository(error) = self {
            error.stale_quota()
        } else {
            None
        }
    }
}

impl Repository {
    pub(in crate::repository) async fn with_resume_quota<
        T,
        E: ResumeError,
        F: Future<Output = Result<T, E>>,
    >(
        &self,
        mut prepare: impl FnMut() -> F,
    ) -> Result<T, E> {
        let mut refreshed = false;
        loop {
            let result = Box::pin(prepare()).await;
            if !refreshed {
                if let Some(owner) = result.as_ref().err().and_then(ResumeError::stale_quota) {
                    Box::pin(self.refresh_resume_quota(owner)).await?;
                    refreshed = true;
                    continue;
                }
            }
            return result;
        }
    }

    async fn refresh_resume_quota(&self, owner: &str) -> Result<(), Error> {
        // Lock stripes bound memory and concurrent lookups. After a wait,
        // re-read the owner's cooldown, including unsuccessful attempts.
        let mut hash = DefaultHasher::new();
        owner.hash(&mut hash);
        let _guard = self.resume_quota_locks
            [hash.finish() as usize % self.resume_quota_locks.len()]
        .lock()
        .await;
        let users = self.db.collection::<Document>("users");
        let owner_query = doc! {"_id":owner, "suspended":{"$exists":false}};
        let fields = doc! {"loginCredentials":1,"nonloginCredentials":1,"primaryEmail":1,
        "isAdmin":1, "rustLdapQuotaCheckedAt":1};
        let (directory, email) = {
            let mut snapshot = self.gateway_snapshot().await?;
            let user = users
                .find_one(owner_query.clone())
                .projection(fields.clone())
                .session(&mut snapshot)
                .await
                .map_err(storage_error("ldap.resume_owner"))?
                .ok_or(Error::GrainUnavailable)?;
            if quota_recent(&user) || super::super::admin_users::require_admin(&user).is_ok() {
                return Ok(());
            }
            let directory = self.directory_in_session(&mut snapshot).await?;
            let enabled = |key: &str| super::super::presentation::truth(directory.0.get(key));
            if !(self.billing_enabled || enabled("quotaEnabled"))
                || !enabled("quotaLdapEnabled")
                || directory.value("quotaLdapAttribute").is_empty()
            {
                return Ok(());
            }
            let settings = self
                .account_settings_projection(&user, &mut snapshot)
                .await?;
            (directory, quota_email(&settings).map(str::to_owned))
        };
        let quota = match &email {
            Some(email) => directory.storage_quota(email).await,
            None => None,
        };
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("ldap.resume_session"))?;
            tx.start_transaction()
                .read_concern(mongodb::options::ReadConcern::snapshot())
                .await
                .map_err(storage_error("ldap.resume_tx"))?;
            let user = users
                .find_one(owner_query.clone())
                .projection(fields.clone())
                .session(&mut tx)
                .await
                .map_err(storage_error("ldap.resume_owner"))?
                .ok_or(Error::GrainUnavailable)?;
            if !quota_recent(&user) {
                self.publish_directory_quota(&mut tx, &user, &directory, email.as_deref(), quota)
                    .await?;
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}
