//! A hosted request belongs to a chain of sessions under the same login.
//! The provider row retains the fulfillment and its pending-token obligation
//! until the requester acknowledges receipt, cancels, or loses the lease.
use super::super::{presentation::at, storage_error, token_hash, writes, Error, Repository};
use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    ClientSession,
};

fn lease_fields() -> Document {
    doc! {"powerboxRequest.requestingSession":1,"rustShellLeaseExpires":1,"rustNativeExpiresAt":1}
}

fn lease_deadline(row: &Document, parent: Option<&String>) -> Result<i64, Error> {
    if at(row, "powerboxRequest.requestingSession").and_then(Bson::as_str)
        != parent.map(String::as_str)
    {
        return Err(Error::GrainUnavailable);
    }
    let end = row
        .get_i64("rustShellLeaseExpires")
        .unwrap_or_default()
        .min(
            row.get_datetime("rustNativeExpiresAt")
                .map(|t| t.timestamp_millis())
                .unwrap_or_default(),
        );
    if end <= DateTime::now().timestamp_millis() {
        return Err(Error::GrainUnavailable);
    }
    Ok(end)
}

// Mongo evaluates the cutoffs when executing the write, including time spent
// acquiring the chain locks or waiting on the database.
fn live_at_write(requester_until: i64) -> Document {
    doc! {"$and":[{"$gt":["$rustNativeExpiresAt","$$NOW"]},
        {"$gt":["$rustShellLeaseExpires",{"$toLong":"$$NOW"}]},
        {"$gt":[DateTime::from_millis(requester_until),"$$NOW"]}]}
}

impl Repository {
    #[cfg(test)]
    pub(crate) async fn poll_provider(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
    ) -> Result<Option<(String, String)>, Error> {
        self.provider_state(login, chain, provider)
            .await
            .map(|(result, _)| result)
    }

    async fn provider_state(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
    ) -> Result<(Option<(String, String)>, i64), Error> {
        if chain.is_empty() {
            return Err(Error::GrainUnavailable);
        }
        let account = self.authorize(login).await?;
        let mut snapshot = self.gateway_snapshot().await?;
        let mut root_until = account.expires;
        let mut earliest = account.expires;
        let mut result = None;
        for (index, id) in chain
            .iter()
            .map(String::as_str)
            .chain([provider])
            .enumerate()
        {
            let mut fields = lease_fields();
            if id == provider {
                fields.insert("powerboxView.fulfill", 1);
            }
            let (_, row) = Box::pin(self.sharing_context(
                &mut snapshot,
                login,
                id,
                &account.account_id,
                fields,
            ))
            .await?;
            let until = lease_deadline(&row, index.checked_sub(1).map(|i| &chain[i]))?;
            if index == 0 {
                root_until = root_until.min(until);
                continue;
            }
            earliest = earliest.min(until);
            if id == provider {
                if let Some(value) = at(&row, "powerboxView.fulfill").and_then(Bson::as_document) {
                    result = Some((
                        value
                            .get_str("token")
                            .map_err(|_| Error::GrainUnavailable)?
                            .to_owned(),
                        value.get_str("descriptor").unwrap_or_default().to_owned(),
                    ));
                }
            }
        }
        let now = DateTime::now().timestamp_millis();
        if earliest.min(root_until) <= now {
            return Err(Error::GrainUnavailable);
        }
        if earliest < account.expires && earliest <= now + 30_000 {
            earliest = self.renew_provider(login, chain, provider).await?;
        }
        let next = if earliest >= account.expires {
            account.expires
        } else {
            earliest - 30_000
        };
        if earliest.min(root_until) <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        Ok((result, next.min(root_until)))
    }

    async fn lock_requesters(
        &self,
        tx: &mut ClientSession,
        login: &str,
        account: &str,
        chain: &[String],
    ) -> Result<i64, Error> {
        let mut until = i64::MAX;
        for (index, id) in chain.iter().enumerate() {
            let (_, row) =
                Box::pin(self.lock_sharing_context(tx, login, id, account, lease_fields())).await?;
            until = until.min(lease_deadline(
                &row,
                index.checked_sub(1).map(|i| &chain[i]),
            )?);
        }
        Ok(until)
    }

    async fn renew_provider(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
    ) -> Result<i64, Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let requester_until = self.lock_requesters(tx, login, &account.account_id, chain).await?;
                let (_, row) = Box::pin(self.lock_sharing_context(tx, login, provider, &account.account_id, lease_fields())).await?;
                let provider_until = lease_deadline(&row, chain.last())?;
                let now = DateTime::now().timestamp_millis();
                if requester_until.min(provider_until) <= now { return Err(Error::GrainUnavailable); }
                let expires = account.expires.min(now + 45_000);
                let ids: Vec<_> = chain[1..].iter().map(String::as_str).chain([provider]).collect();
                let renewed = self.db.collection::<Document>("sessions").update_many(
                    doc! {"_id":{"$in":&ids},"$expr":live_at_write(requester_until)},
                    doc! {"$max":{"timestamp":now},"$set":{"rustShellLeaseExpires":expires,"rustNativeExpiresAt":DateTime::from_millis(expires)}})
                    .session(&mut *tx).await.map_err(storage_error("powerbox.renew"))?;
                if renewed.matched_count != ids.len() as u64 { return Err(Error::GrainUnavailable); }
                Ok(expires)
            }.await;
            write.finish(outcome).await
        }).await
    }

    pub(crate) async fn wait_provider(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
        next_check: &std::cell::Cell<i64>,
    ) -> Result<Option<(String, String)>, Error> {
        use tokio::time::{sleep, sleep_until, Duration, Instant};
        let stop = Instant::now() + Duration::from_secs(8);
        let mut changes = self.session_readiness.subscribe(provider);
        let mut health = self.grain_session_changes.subscribe();
        loop {
            changes.changes.borrow_and_update();
            if !health.borrow_and_update().ready {
                return Err(Error::Unavailable);
            }
            // Subscribe before the indexed read so a fulfillment between RPCs or
            // during this read cannot be missed. Only prove the chain to deliver or renew.
            let row = self
                .db
                .collection::<Document>("sessions")
                .find_one(doc! {"_id":provider})
                .projection(
                    doc! {"_id":0,"pending":{"$ne":[{"$type":"$powerboxView.fulfill"},"missing"]}},
                )
                .await
                .map_err(storage_error("powerbox.wait"))?
                .ok_or(Error::GrainUnavailable)?;
            let now = DateTime::now().timestamp_millis();
            if row.get_bool("pending").unwrap_or(false) || next_check.get() <= now {
                let (result, next) = self.provider_state(login, chain, provider).await?;
                next_check.set(next);
                if result.is_some() {
                    return Ok(result);
                }
            }
            let remaining = next_check
                .get()
                .saturating_sub(DateTime::now().timestamp_millis())
                .max(0);
            tokio::select! {
                _ = sleep_until(stop) => return Ok(None),
                _ = sleep(Duration::from_millis(remaining as u64)) => {},
                ready = health.changed() => { ready.map_err(|_| Error::Unavailable)?; next_check.set(0); },
                change = changes.changes.changed() => change.map_err(|_| Error::Unavailable)?,
            }
        }
    }

    pub(crate) async fn acknowledge_provider(
        &self,
        login: &str,
        chain: &[String],
        provider: &str,
        token: &str,
    ) -> Result<(), Error> {
        let requester = chain.last().ok_or(Error::GrainUnavailable)?;
        let hash = token_hash(token);
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(login).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let requester_until = self.lock_requesters(tx, login, &account.account_id, chain).await?;
                let sessions = self.db.collection::<Document>("sessions");
                let filter = doc! {"_id":provider,"powerboxRequest.requestingSession":requester};
                let row = sessions.find_one(filter.clone()).session(&mut *tx).await
                    .map_err(storage_error("powerbox.ack"))?.ok_or(Error::GrainUnavailable)?;
                let now = DateTime::now().timestamp_millis();
                if requester_until <= now || row.get_datetime("rustNativeExpiresAt").map_or(true, |t| t.timestamp_millis() <= now) { return Err(Error::GrainUnavailable); }
                if row.get_str("rustPowerboxAck").ok() == Some(hash.as_str()) { return Ok(()); }
                Box::pin(self.lock_sharing_grain(tx, login, provider, &account.account_id)).await?;
                if at(&row,"powerboxView.fulfill.token").and_then(Bson::as_str) != Some(token) {
                    return Err(Error::GrainUnavailable);
                }
                // A minimal receipt can answer a retried acknowledgement, but
                // cannot launch, renew, or hold the provider grain open.
                let receipt = doc! {"_id":provider,"rustShellSession":true,"powerboxRequest":{"requestingSession":requester},
                    "rustPowerboxAck":&hash,"rustNativeExpiresAt":DateTime::from_millis(DateTime::now().timestamp_millis()+300_000)};
                let mut filter = filter;
                filter.insert("$expr", live_at_write(requester_until));
                let replaced = sessions.replace_one(filter, receipt).session(&mut *tx).await.map_err(storage_error("powerbox.ack"))?;
                if replaced.matched_count != 1 { return Err(Error::GrainUnavailable); }
                self.forget_pending_result(tx, &hash, provider, requester).await?;
                self.close_provider_children(tx, provider).await?;
                Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};
    use tokio::time::timeout;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn idle_hosted_wait_reads_only_its_provider() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let sessions = repo.db.collection::<Document>("sessions");
        sessions
            .insert_many([doc! {"_id":"provider"}, doc! {"_id":"unrelated"}])
            .await
            .unwrap();
        let mut health = repo.grain_session_changes.subscribe();
        timeout(Duration::from_secs(10), health.wait_for(|s| s.ready))
            .await
            .unwrap()
            .unwrap();
        let fence = || async {
            let mut tls = repo.tls_changes.subscribe();
            repo.db
                .collection::<Document>("settings")
                .update_one(doc! {"_id":"tlsKeys"}, doc! {"$inc":{"sequence":1}})
                .upsert(true)
                .await
                .unwrap();
            timeout(Duration::from_secs(5), tls.changed())
                .await
                .unwrap()
                .unwrap();
        };
        fence().await;
        repo.db.run_command(doc! {"profile":2,"filter":{"command.find":{"$in":["sessions","users","rustShellLinkedSessions","grains"]}}})
            .await.unwrap();

        // The last successful chain proof scheduled renewal well after this wait.
        let next = Cell::new(DateTime::now().timestamp_millis() + 45_000);
        let requester = ["requester".to_owned()];
        let wait = repo.wait_provider("login", &requester, "provider", &next);
        tokio::pin!(wait);
        assert!(timeout(Duration::from_millis(200), &mut wait)
            .await
            .is_err());
        sessions
            .update_one(doc! {"_id":"unrelated"}, doc! {"$set":{"hasLoaded":true}})
            .await
            .unwrap();
        // An observed settings write fences the preceding unrelated row change.
        fence().await;
        assert!(timeout(Duration::from_millis(100), &mut wait)
            .await
            .is_err());
        let profile = repo.db.collection::<Document>("system.profile");
        assert_eq!(profile.count_documents(doc! {"command.find":{"$in":["sessions","grains","users","rustShellLinkedSessions"]}}).await.unwrap(), 1);
        sessions.delete_one(doc! {"_id":"provider"}).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(5), wait).await.unwrap(),
            Err(Error::GrainUnavailable)
        );
    }
}
