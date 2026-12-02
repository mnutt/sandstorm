//! A hosted request belongs to a chain of sessions under the same login.
//! Delivery and cancellation both remove the provider row. Only the winner
//! can take its result, and only cancellation revokes the waiting token.
use super::super::{presentation::at, storage_error, token_hash, writes, Error, Repository};
use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    ClientSession,
};

impl Repository {
    pub(crate) async fn poll_provider(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
    ) -> Result<Option<(String, String)>, Error> {
        let requester = chain.last().ok_or(Error::GrainUnavailable)?;
        let sessions = self.db.collection::<Document>("sessions");
        let filter = doc! {"_id":provider,"powerboxRequest.requestingSession":requester};
        // A waiting poll usually needs no write. Read authority and all lease
        // deadlines from one snapshot before deciding whether to renew or deliver.
        let account = self.authorize(login).await?;
        let mut snapshot = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("powerbox.poll_snapshot"))?;
        let renew_before = account
            .expires
            .min(DateTime::now().timestamp_millis() + 30_000);
        let mut renew = false;
        let mut fulfilled = false;
        for (index, id) in chain
            .iter()
            .map(String::as_str)
            .chain([provider])
            .enumerate()
        {
            let fields = doc! {"powerboxRequest.requestingSession":1,"rustShellLeaseExpires":1,"rustNativeExpiresAt":1,"powerboxView.fulfill.token":1};
            let (_, row) = Box::pin(self.sharing_context(
                &mut snapshot,
                login,
                id,
                &account.account_id,
                fields,
            ))
            .await?;
            if index == 0 {
                continue;
            }
            if at(&row, "powerboxRequest.requestingSession").and_then(Bson::as_str)
                != Some(chain[index - 1].as_str())
            {
                return Err(Error::GrainUnavailable);
            }
            renew |= row.get_i64("rustShellLeaseExpires").unwrap_or_default() < renew_before
                || row
                    .get_datetime("rustNativeExpiresAt")
                    .map(|t| t.timestamp_millis())
                    .unwrap_or_default()
                    < renew_before;
            if id == provider {
                fulfilled = at(&row, "powerboxView.fulfill").is_some();
            }
        }
        if !renew && !fulfilled {
            return Ok(None);
        }
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                for id in chain.iter().map(String::as_str).chain([provider]) {
                    Box::pin(self.lock_sharing_grain(tx, login, id, &account.account_id)).await?;
                }
                let row = sessions.find_one(filter.clone()).session(&mut *tx).await
                    .map_err(storage_error("powerbox.result"))?.ok_or(Error::GrainUnavailable)?;
                if let Some(result) = at(&row, "powerboxView.fulfill").and_then(Bson::as_document) {
                    let token = result.get_str("token").map_err(|_| Error::GrainUnavailable)?;
                    let descriptor = result.get_str("descriptor").unwrap_or_default();
                    sessions.delete_one(filter.clone()).session(&mut *tx).await
                        .map_err(storage_error("powerbox.deliver"))?;
                    self.forget_pending_result(tx, &token_hash(token), provider, requester).await?;
                    self.close_provider_children(tx, provider).await?;
                    return Ok(Some((token.to_owned(),descriptor.to_owned())));
                }
                let now = DateTime::now().timestamp_millis();
                let expires = account.expires.min(now + 45_000);
                sessions.update_many(doc! {"_id":{"$in":chain[1..].iter().map(String::as_str).chain([provider]).collect::<Vec<_>>() }},
                    doc! {"$max":{"timestamp":now},"$set":{"rustShellLeaseExpires":expires,"rustNativeExpiresAt":DateTime::from_millis(expires)}})
                    .session(&mut *tx).await.map_err(storage_error("powerbox.renew"))?;
                Ok(None)
            }.await;
            write.finish(outcome).await
        }).await
    }

    pub(crate) async fn close_provider(
        &self,
        requester: &str,
        provider: &str,
    ) -> Result<(), Error> {
        self.close_session_tree(doc! {"_id":provider,"rustShellSession":true,"powerboxRequest.requestingSession":requester}).await
    }

    pub(in crate::repository) async fn close_session_tree(
        &self,
        filter: Document,
    ) -> Result<(), Error> {
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("powerbox.close"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("powerbox.close"))?;
            if let Some(row) = self
                .db
                .collection::<Document>("sessions")
                .find_one_and_delete(filter.clone())
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.close"))?
            {
                self.revoke_pending_result(&mut tx, &row).await?;
                self.close_provider_children(
                    &mut tx,
                    row.get_str("_id").map_err(|_| Error::GrainUnavailable)?,
                )
                .await?;
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    async fn close_provider_children(
        &self,
        tx: &mut ClientSession,
        root: &str,
    ) -> Result<(), Error> {
        // Issuing a child writes its parent in the same transaction. A racing
        // issuance therefore either appears here or retries against a closed parent.
        let sessions = self.db.collection::<Document>("sessions");
        let mut parents = vec![root.to_owned()];
        while let Some(parent) = parents.pop() {
            while let Some(row) = sessions
                .find_one_and_delete(
                    doc! {"rustShellSession":true,"powerboxRequest.requestingSession":&parent},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.close_children"))?
            {
                self.revoke_pending_result(tx, &row).await?;
                parents.push(
                    row.get_str("_id")
                        .map_err(|_| Error::GrainUnavailable)?
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    pub(in crate::repository) async fn revoke_pending_result(
        &self,
        tx: &mut ClientSession,
        row: &Document,
    ) -> Result<(), Error> {
        if let (Some(token), Some(requester)) = (
            at(row, "powerboxView.fulfill.token").and_then(Bson::as_str),
            at(row, "powerboxRequest.requestingSession").and_then(Bson::as_str),
        ) {
            if let Ok(provider) = row.get_str("_id") {
                self.forget_pending_result(tx, &token_hash(token), provider, requester)
                    .await?;
            }
            self.remove_tokens(
                doc! {"_id":token_hash(token),"owner.clientPowerboxRequest.sessionId":requester},
                tx,
            )
            .await?;
        }
        Ok(())
    }
}
