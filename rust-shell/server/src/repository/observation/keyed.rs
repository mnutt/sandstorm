//! Coalescing wakeups shared by subscribers to the same document or account.
use std::sync::Arc;

#[derive(Default)]
pub(in crate::repository) struct KeyedSignals(
    std::sync::Mutex<std::collections::HashMap<String, SignalSender>>,
);

struct SignalSender {
    changes: tokio::sync::watch::Sender<()>,
    subscribers: usize,
}

pub(in crate::repository) struct KeySubscription {
    registry: Arc<KeyedSignals>,
    pub key: String,
    pub changes: tokio::sync::watch::Receiver<()>,
}

impl KeyedSignals {
    pub fn subscribe(self: &Arc<Self>, key: &str) -> KeySubscription {
        let mut senders = self.0.lock().unwrap();
        let sender = senders
            .entry(key.to_owned())
            .or_insert_with(|| SignalSender {
                changes: tokio::sync::watch::channel(()).0,
                subscribers: 0,
            });
        sender.subscribers += 1;
        let changes = sender.changes.subscribe();
        KeySubscription {
            registry: self.clone(),
            key: key.to_owned(),
            changes,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    pub fn notify_all(&self) {
        for sender in self.0.lock().unwrap().values() {
            sender.changes.send_replace(());
        }
    }

    pub fn notify(&self, key: &str) {
        if let Some(sender) = self.0.lock().unwrap().get(key) {
            sender.changes.send_replace(());
        }
    }
}

impl Drop for KeySubscription {
    fn drop(&mut self) {
        let mut senders = self.registry.0.lock().unwrap();
        let sender = senders.get_mut(&self.key).unwrap();
        sender.subscribers -= 1;
        if sender.subscribers == 0 {
            senders.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::repository::test_replica::fixture;
    use mongodb::bson::{doc, DateTime, Document};
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn readiness_reads_only_its_session_and_stops_at_expiry() {
        let (_dir, _mongo, repo) = fixture().await;
        timeout(Duration::from_secs(10), check_readiness(&repo))
            .await
            .unwrap();
    }

    async fn check_readiness(repo: &crate::repository::Repository) {
        let db = &repo.db;
        let sessions = db.collection::<Document>("sessions");
        let now = DateTime::now().timestamp_millis();
        for id in ["waiting", "other"] {
            sessions.insert_one(doc! {"_id":id,"rustOwnerLogin":"owner","rustShellSession":true,"rustShellLeaseExpires":now+60_000}).await.unwrap();
        }
        let mut tls = repo.tls_changes.subscribe();
        let barrier =
            async |tls: &mut tokio::sync::watch::Receiver<crate::repository::Observation>| {
                db.collection::<Document>("settings")
                    .update_one(doc! {"_id":"tlsKeys"}, doc! {"$inc":{"sequence":1}})
                    .upsert(true)
                    .await
                    .unwrap();
                tls.changed().await.unwrap();
            };
        tls.wait_for(|state| state.ready).await.unwrap();
        barrier(&mut tls).await;
        db.run_command(doc! {"profile":2,"filter":{"command.find":"sessions"}})
            .await
            .unwrap();
        let wait = repo.session_response("waiting", None);
        tokio::pin!(wait);
        assert!(timeout(Duration::from_millis(150), &mut wait)
            .await
            .is_err());
        sessions
            .update_one(doc! {"_id":"other"}, doc! {"$set":{"hasLoaded":true}})
            .await
            .unwrap();
        db.collection::<Document>("users")
            .insert_one(doc! {"_id":"unrelated"})
            .await
            .unwrap();
        barrier(&mut tls).await;
        assert!(timeout(Duration::from_millis(100), &mut wait)
            .await
            .is_err());
        let profile = db.collection::<Document>("system.profile");
        assert_eq!(
            profile
                .count_documents(doc! {"command.find":"sessions","command.filter._id":"waiting"})
                .await
                .unwrap(),
            1
        );
        sessions
            .update_one(doc! {"_id":"waiting"}, doc! {"$set":{"hasLoaded":true}})
            .await
            .unwrap();
        wait.await.unwrap();

        sessions.update_one(doc! {"_id":"other"},doc! {"$set":{"hasLoaded":false,"rustShellLeaseExpires":DateTime::now().timestamp_millis()+500}}).await.unwrap();
        assert_eq!(
            repo.session_response("other", None).await,
            Err(crate::repository::Error::GrainUnavailable)
        );
        sessions
            .update_one(doc! {"_id":"waiting"}, doc! {"$set":{"hasLoaded":false}})
            .await
            .unwrap();
        let suspended = repo.session_response("waiting", None);
        tokio::pin!(suspended);
        assert!(timeout(Duration::from_millis(100), &mut suspended)
            .await
            .is_err());
        repo.reset_observation(false, true);
        assert_eq!(suspended.await, Err(crate::repository::Error::Unavailable));
    }
}
