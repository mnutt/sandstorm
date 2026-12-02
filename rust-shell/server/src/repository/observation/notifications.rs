use super::Repository;
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, Document},
    change_stream::event::{ChangeStreamEvent, OperationType},
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, Weak},
};

// A read-state change reaches bell subscribers but cannot change a package reference.
pub(super) fn read_state_only(event: &ChangeStreamEvent<Document>) -> bool {
    event.operation_type == OperationType::Update
        && event.update_description.as_ref().is_some_and(|u| {
            let set = u.updated_fields.len() == 1
                && u.updated_fields.contains_key("isUnread")
                && u.removed_fields.is_empty();
            let unset = u.updated_fields.is_empty() && u.removed_fields == ["isUnread"];
            (set || unset) && u.truncated_arrays.as_ref().is_none_or(Vec::is_empty)
        })
}

// Keep one sender per actively observed recipient. The same signal serves
// their root and bell projections, independently of the broad health channel.
#[derive(Default)]
pub(in crate::repository) struct AccountNotices(
    std::sync::Mutex<std::collections::HashMap<String, NoticeSender>>,
);

struct NoticeSender {
    changes: tokio::sync::watch::Sender<()>,
    subscribers: usize,
}

pub(in crate::repository) struct NoticeSubscription {
    registry: Arc<AccountNotices>,
    pub account: String,
    pub changes: tokio::sync::watch::Receiver<()>,
}

impl AccountNotices {
    pub fn subscribe(self: &Arc<Self>, account: &str) -> NoticeSubscription {
        let mut senders = self.0.lock().unwrap();
        let sender = senders
            .entry(account.to_owned())
            .or_insert_with(|| NoticeSender {
                changes: tokio::sync::watch::channel(()).0,
                subscribers: 0,
            });
        sender.subscribers += 1;
        let changes = sender.changes.subscribe();
        NoticeSubscription {
            registry: self.clone(),
            account: account.to_owned(),
            changes,
        }
    }

    pub(super) fn route(
        &self,
        event: &ChangeStreamEvent<Document>,
        updates: &PendingUpdates,
    ) -> bool {
        if self.0.lock().unwrap().is_empty() {
            return false;
        }
        match event.operation_type {
            OperationType::Insert => {
                if let Some(account) = event
                    .full_document
                    .as_ref()
                    .and_then(|d| d.get_str("userId").ok())
                {
                    self.notify(account);
                    return true;
                }
            }
            OperationType::Update
                if event.update_description.as_ref().is_some_and(|u| {
                    u.updated_fields
                        .keys()
                        .chain(&u.removed_fields)
                        .chain(u.truncated_arrays.iter().flatten().map(|a| &a.field))
                        .all(|field| field != "userId" && !field.starts_with("userId."))
                }) =>
            {
                if let Some(id) = event
                    .document_key
                    .as_ref()
                    .and_then(|d| d.get_str("_id").ok())
                {
                    updates.push(id);
                    return true;
                }
            }
            _ => {}
        }
        // Transfers, replacements, and deletes without an owner need a broad wake.
        false
    }

    fn notify(&self, account: &str) {
        if let Some(sender) = self.0.lock().unwrap().get(account) {
            sender.changes.send_replace(());
        }
    }
}

impl Drop for NoticeSubscription {
    fn drop(&mut self) {
        let mut senders = self.registry.0.lock().unwrap();
        let sender = senders.get_mut(&self.account).unwrap();
        sender.subscribers -= 1;
        if sender.subscribers == 0 {
            senders.remove(&self.account);
        }
    }
}

// Batch lookups off the authority stream. Overflow, missing rows, and
// transient lookup failures fall back to one broad shell/bell invalidation.
pub(super) struct PendingUpdates {
    ids: Mutex<Option<HashSet<String>>>,
    wake: tokio::sync::Notify,
}

impl Default for PendingUpdates {
    fn default() -> Self {
        Self {
            ids: Mutex::new(Some(HashSet::new())),
            wake: Default::default(),
        }
    }
}

impl PendingUpdates {
    fn push(&self, id: &str) {
        let mut batch = self.ids.lock().unwrap();
        if let Some(ids) = &mut *batch {
            ids.insert(id.to_owned());
            if ids.len() > 1024 {
                *batch = None;
            }
        }
        self.wake.notify_one();
    }

    async fn recipients(db: &mongodb::Database, ids: HashSet<String>) -> Option<HashSet<String>> {
        let count = ids.len();
        let ids: Vec<_> = ids.into_iter().collect();
        let rows: Vec<Document> = db
            .collection::<Document>("notifications")
            .find(doc! {"_id":{"$in":ids}})
            .projection(doc! {"_id":0, "userId":1})
            // A locally visible transfer could roll back without a change
            // event for the old recipient. Route from committed ownership.
            .read_concern(mongodb::options::ReadConcern::majority())
            .selection_criteria(mongodb::options::SelectionCriteria::ReadPreference(
                mongodb::options::ReadPreference::Primary,
            ))
            .await
            .ok()?
            .try_collect()
            .await
            .ok()?;
        if rows.len() != count {
            return None;
        }
        rows.iter()
            .map(|doc| doc.get_str("userId").ok().map(str::to_owned))
            .collect()
    }

    pub(super) async fn resolve(&self, owner: &Weak<Repository>, db: &mongodb::Database) {
        loop {
            self.wake.notified().await;
            let ids = self.ids.lock().unwrap().replace(HashSet::new());
            let recipients = match ids {
                Some(ids) if ids.is_empty() => continue,
                Some(ids) => tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    Self::recipients(db, ids),
                )
                .await
                .ok()
                .flatten(),
                None => None,
            };
            let Some(repo) = owner.upgrade() else { return };
            if let Some(recipients) = recipients {
                for account in recipients {
                    repo.account_notices.notify(&account);
                }
            } else {
                repo.changes.send_modify(|_| {});
                repo.notification_list_changes.send_modify(|_| {});
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn read_state_only_skips_maintenance_but_package_changes_and_deletes_wake_it() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let notes = repo.db.collection::<Document>("notifications");
        let mut files = repo.subscribe_file_changes();
        let mut bell = repo.account_notices.subscribe("recipient");
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            files.wait_for(|ready| *ready).await.unwrap();
            notes
                .insert_one(doc! {"_id":"n","userId":"recipient","isUnread":true,
                "appUpdates":{"app":{"packageId":"old"}}})
                .await
                .unwrap();
            files.changed().await.unwrap();
            bell.changes.changed().await.unwrap();

            for change in [
                doc! {"$set":{"isUnread":false}},
                doc! {"$unset":{"isUnread":1}},
            ] {
                notes.update_one(doc! {"_id":"n"}, change).await.unwrap();
                bell.changes.changed().await.unwrap();
                assert!(!files.has_changed().unwrap());
            }
            notes
                .update_one(
                    doc! {"_id":"n"},
                    doc! {"$set":{
                    "isUnread":true,"appUpdates.app.packageId":"new"}},
                )
                .await
                .unwrap();
            files.changed().await.unwrap();
            notes
                .update_one(
                    doc! {"_id":"n"},
                    doc! {"$set":{"isUnread":false},
                    "$unset":{"appUpdates.app":1}},
                )
                .await
                .unwrap();
            files.changed().await.unwrap();
            notes.delete_one(doc! {"_id":"n"}).await.unwrap();
            files.changed().await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn resolver_batches_updates_and_falls_back_without_revoking_authority() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let ids: Vec<_> = (0..128).map(|i| i.to_string()).collect();
        let notes = repo.db.collection::<Document>("notifications");
        notes
            .insert_many(ids.iter().map(|id| doc! {"_id":id, "userId":"recipient"}))
            .await
            .unwrap();
        let mut tls = repo.tls_changes.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tls.wait_for(|s| s.ready).await.unwrap();
            repo.db
                .collection::<Document>("settings")
                .insert_one(doc! {"_id":"tlsKeys"})
                .await
                .unwrap();
            tls.changed().await.unwrap();
            repo.db
                .run_command(doc! {"profile":2, "filter":{"command.find":"notifications"}})
                .await
                .unwrap();
            let mut sub = repo.account_notices.subscribe("recipient");
            let mut broad = repo.changes.subscribe();
            let authority = repo.network_watch(None);
            let proof = authority.changes.subscribe();
            let pending = PendingUpdates::default();
            for id in ids {
                pending.push(&id);
            }
            let owner = Arc::downgrade(&repo);
            tokio::select! {
                _ = pending.resolve(&owner, &repo.db) => panic!("resolver stopped"),
                _ = async {
                    sub.changes.changed().await.unwrap();
                    assert!(!broad.has_changed().unwrap());
                    assert_eq!(repo.db.collection::<Document>("system.profile")
                        .count_documents(doc! {"command.find":"notifications"}).await.unwrap(),1);
                    pending.push("deleted-between-event-and-lookup");
                    broad.changed().await.unwrap();
                    assert!(!proof.has_changed().unwrap());
                } => {},
            }
        })
        .await
        .unwrap();
    }
}
