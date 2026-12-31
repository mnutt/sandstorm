use super::Repository;
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, Document},
    change_stream::event::{ChangeStreamEvent, OperationType},
};
use std::{
    collections::HashSet,
    sync::{Mutex, Weak},
};

// Package cleanup reads appUpdates.<app>.packageId. Inserts carry the full
// document, while deletes and replacements may remove an old reference.
pub(super) fn bell_only(event: &ChangeStreamEvent<Document>) -> bool {
    if event.operation_type == OperationType::Insert {
        return event
            .full_document
            .as_ref()
            .is_some_and(|d| !d.contains_key("appUpdates"));
    }
    super::changes_only(event, |field| {
        matches!(
            field,
            "isUnread"
                | "count"
                | "timestamp"
                | "nativeBackgroundGroup"
                | "nativeSessionGroup"
                | "text"
                | "details"
                | "permissionIndex"
                | "direct"
        ) || field.starts_with("text.")
            || field.starts_with("details.")
    })
}

pub(super) fn route(
    watchers: &super::KeyedSignals,
    event: &ChangeStreamEvent<Document>,
    updates: &PendingUpdates,
) -> bool {
    if watchers.is_empty() {
        return false;
    }
    match event.operation_type {
        OperationType::Insert => {
            if let Some(account) = event
                .full_document
                .as_ref()
                .and_then(|d| d.get_str("userId").ok())
            {
                watchers.notify(account);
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
    use std::sync::Arc;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn activity_markers_wake_grain_lists_and_grouped_bells_wake_the_recipient() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            check_activity_routing(&repo),
        )
        .await
        .unwrap();
    }

    async fn check_activity_routing(repo: &Repository) {
        let grains = repo.db.collection::<Document>("grains");
        let tokens = repo.db.collection::<Document>("apiTokens");
        let notes = repo.db.collection::<Document>("notifications");
        let mut bell = repo.account_notices.subscribe("recipient");
        let mut files = repo.subscribe_file_changes();
        files.wait_for(|ready| *ready).await.unwrap();
        grains
            .insert_one(doc! {"_id":"g","ownerSeenAllActivity":true})
            .await
            .unwrap();
        tokens
            .insert_one(
                doc! {"_id":"t","owner":{"user":{"accountId":"recipient","seenAllActivity":true}}},
            )
            .await
            .unwrap();
        // Observe a later event on the same stream before subscribing to the
        // broad signals. Initial grain/token inserts must not affect assertions.
        notes
            .insert_one(doc! {"_id":"barrier","userId":"recipient"})
            .await
            .unwrap();
        bell.changes.changed().await.unwrap();
        let proof = repo.network_watch(None);
        let mut proof_changes = proof.changes.subscribe();
        let mut grains_changed = repo.grain_list_changes.subscribe();
        let notices_changed = repo.notification_list_changes.subscribe();
        let mut shell = repo.changes.subscribe();
        let installs = repo.installation_changes.subscribe();
        let unrelated = repo.account_notices.subscribe("other");
        for (collection, id, marker) in [
            (&grains, "g", "ownerSeenAllActivity"),
            (&tokens, "t", "owner.user.seenAllActivity"),
        ] {
            for change in ["$unset", "$set"] {
                collection
                    .update_one(doc! {"_id":id}, doc! {change:{marker:true}})
                    .await
                    .unwrap();
                // A later insert is a barrier on the same change stream. Check
                // each marker and direction before issuing the next write.
                notes.insert_one(doc! {"userId":"recipient"}).await.unwrap();
                bell.changes.changed().await.unwrap();
                assert!(grains_changed.has_changed().unwrap(), "{marker} {change}");
                assert!(shell.has_changed().unwrap(), "{marker} {change}");
                grains_changed.borrow_and_update();
                shell.borrow_and_update();
            }
        }
        notes
            .insert_one(doc! {"_id":"n","userId":"recipient","grainId":"g",
            "nativeBackgroundGroup":true,"count":1,"isUnread":true})
            .await
            .unwrap();
        bell.changes.changed().await.unwrap();
        notes
            .update_one(
                doc! {"_id":"n"},
                doc! {"$inc":{"count":1},"$set":{
                "timestamp":mongodb::bson::DateTime::now(),"text":{"defaultText":"posted"}}},
            )
            .await
            .unwrap();
        bell.changes.changed().await.unwrap();
        assert!(!proof_changes.has_changed().unwrap());
        assert!(!grains_changed.has_changed().unwrap());
        assert!(!notices_changed.has_changed().unwrap());
        assert!(!shell.has_changed().unwrap());
        assert!(!installs.has_changed().unwrap());
        assert!(!files.has_changed().unwrap());
        assert!(!unrelated.changes.has_changed().unwrap());
        tokens
            .update_one(
                doc! {"_id":"t"},
                doc! {"$unset":{"owner.user.seenAllActivity":1},
                "$set":{"revoked":true}},
            )
            .await
            .unwrap();
        proof_changes.changed().await.unwrap();
    }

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
