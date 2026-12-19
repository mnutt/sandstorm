//! One database stream, with invalidation routed by projection dependencies.
//! Deletes often carry only an ID, so collection-level routing is conservative.
use super::{storage_error, Repository};
use futures::TryStreamExt;
use mongodb::{
    bson::Document,
    change_stream::event::{ChangeStreamEvent, OperationType},
};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Default)]
pub(crate) struct Observation {
    pub ready: bool,
    pub epoch: u64,
    pub menu_revision: u64,
}

// Only a described field update can bypass the conservative collection routing.
fn changes_only(event: &ChangeStreamEvent<Document>, allowed: impl Fn(&str) -> bool) -> bool {
    event.operation_type == OperationType::Update
        && event.update_description.as_ref().is_some_and(|u| {
            (!u.updated_fields.is_empty() || !u.removed_fields.is_empty())
                && u.truncated_arrays.as_ref().is_none_or(Vec::is_empty)
                && u.updated_fields
                    .keys()
                    .chain(&u.removed_fields)
                    .all(|k| allowed(k))
        })
}

fn install_change(
    collection: Option<&str>,
    id: Option<&str>,
    event: &ChangeStreamEvent<Document>,
) -> Option<super::installations::InstallChange> {
    use super::installations::InstallChange::*;
    let changed = match collection {
        Some("packages") => id.map(|id| Package(id.into())),
        Some("users") => id.map(|id| User(id.into())),
        Some("rustShellLinkedSessions") => id.map(|id| Session(id.into())),
        Some("settings") if id.is_none_or(|id| id == "organizationMembership") => Some(All),
        Some("grains" | "userActions") => {
            if changes_only(event, |path| {
                !matches!(
                    path.split('.').next(),
                    Some("userId" | "appId" | "packageId" | "appVersion")
                )
            }) {
                return None;
            }
            // A replacement, transfer or delete can remove the previous
            // owner's reference. Only inserts have an unambiguous audience.
            if event.operation_type == OperationType::Insert {
                event.full_document.as_ref().and_then(|row| {
                    Some(AccountApp(
                        row.get_str("userId").ok()?.into(),
                        row.get_str("appId").ok()?.into(),
                    ))
                })
            } else {
                Some(All)
            }
        }
        None => Some(All),
        _ => return None,
    };
    Some(changed.unwrap_or(All))
}

fn authority_collection(collection: Option<&str>) -> bool {
    matches!(
        collection,
        None | Some(
            "sessions"
                | "devpackages"
                | "settings"
                | "apiTokens"
                | "users"
                | "grains"
                | "rustShellLinkedSessions"
                | "standaloneDomains"
                | "rustShellStandaloneLogins"
        )
    )
}

fn shell_collection(collection: Option<&str>) -> bool {
    matches!(
        collection,
        None | Some(
            "users"
                | "rustShellLinkedSessions"
                | "notifications"
                | "grains"
                | "apiTokens"
                | "packages"
                | "devpackages"
                | "userActions"
        )
    )
}

mod keyed;
mod notifications;
pub(super) use keyed::{KeySubscription, KeyedSignals};

type Dependencies = std::collections::HashMap<&'static str, std::collections::HashSet<String>>;
tokio::task_local! { static NETWORK_READS: std::cell::RefCell<Dependencies>; }

// A query over several documents records the whole collection ("*"). Queries
// outside a network authorization proof do not allocate a dependency set.
pub(super) fn network_read(collection: &'static str, id: &str) {
    let _ = NETWORK_READS.try_with(|reads| {
        reads
            .borrow_mut()
            .entry(collection)
            .or_default()
            .insert(id.to_owned());
    });
}

#[derive(Default)]
struct WatchReads {
    proven: Option<Arc<Dependencies>>,
    // A retry can discover a different path. Until that proof is accepted,
    // the connection still relies on the previously accepted dependencies.
    accepted: Option<Arc<Dependencies>>,
    // Revocations received since the start of the current snapshot.
    pending: Option<PendingChanges>,
}

#[derive(Default)]
struct PendingChanges {
    lost_grants: std::collections::HashSet<String>,
    // Dependencies of an in-flight snapshot are only known when it finishes.
    updated: std::collections::HashSet<(String, Option<String>)>,
}

fn matches_dependency(reads: &Dependencies, collection: &str, id: Option<&str>) -> bool {
    reads
        .get(collection)
        .is_some_and(|ids| id.is_none_or(|id| ids.contains("*") || ids.contains(id)))
}

pub(crate) struct NetworkWatch {
    pub changes: tokio::sync::watch::Sender<Observation>,
    reads: std::sync::Mutex<WatchReads>,
}

impl NetworkWatch {
    pub(crate) async fn track<T, E>(
        &self,
        proof: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        // While the snapshot is in flight its dependencies are unknown. A
        // concurrent change must invalidate the result even on the first read.
        // Network operations can cancel a proof while the capability stays alive.
        // Stop collecting change IDs as soon as that future is dropped.
        struct PendingProof<'a>(&'a std::sync::Mutex<WatchReads>);
        impl Drop for PendingProof<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap().pending = None;
            }
        }
        self.reads.lock().unwrap().pending = Some(Default::default());
        let _pending = PendingProof(&self.reads);
        NETWORK_READS
            .scope(Default::default(), async {
                let result = proof.await;
                let mut reads = self.reads.lock().unwrap();
                let pending = reads.pending.take().unwrap_or_default();
                reads.proven = result
                    .as_ref()
                    .ok()
                    .map(|_| NETWORK_READS.with(|r| Arc::new(r.take())));
                if reads
                    .proven
                    .as_ref()
                    .and_then(|d| d.get("apiTokens"))
                    .is_some_and(|ids| !ids.is_disjoint(&pending.lost_grants))
                {
                    self.changes.send_modify(|s| s.epoch += 1);
                } else if reads.proven.as_ref().is_some_and(|deps| {
                    pending
                        .updated
                        .iter()
                        .any(|(name, id)| matches_dependency(deps, name, id.as_deref()))
                }) {
                    self.changes.send_modify(|_| {});
                }
                result
            })
            .await
    }
    // A soft invalidation requests a fresh snapshot. A lost grant or a gap
    // in observation invalidates the operation even if a later proof succeeds.
    pub(crate) async fn stable_proof<T, F, Fut>(
        &self,
        changes: &mut tokio::sync::watch::Receiver<Observation>,
        proof: F,
    ) -> Result<T, super::Error>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, super::Error>>,
    {
        let epoch = changes.borrow().epoch;
        self.stable_read(changes, epoch, proof).await
    }

    pub(crate) async fn stable_read<T, E, F, Fut>(
        &self,
        changes: &mut tokio::sync::watch::Receiver<Observation>,
        epoch: u64,
        proof: F,
    ) -> Result<T, E>
    where
        E: From<super::Error>,
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        let mut health = changes.clone();
        let invalidated = async move {
            let _ = health.wait_for(|s| !s.ready || s.epoch != epoch).await;
        };
        tokio::pin!(invalidated);
        // Repeated changes to the proof itself must not spin up unbounded DB reads.
        for _ in 0..4 {
            let state = *changes.borrow_and_update();
            if !state.ready || state.epoch != epoch {
                return Err(super::Error::GrainUnavailable.into());
            }
            let result = tokio::select! {
                biased;
                _ = &mut invalidated => return Err(super::Error::GrainUnavailable.into()),
                result = self.track(proof()) => result?,
            };
            let mut reads = self.reads.lock().unwrap();
            let state = changes.borrow();
            if !state.ready || state.epoch != epoch {
                reads.proven = reads.accepted.clone();
                return Err(super::Error::GrainUnavailable.into());
            }
            if !state.has_changed() {
                reads.accepted = reads.proven.clone();
                return Ok(result);
            }
            // A cancelled retry must not retain interests from a discarded path.
            reads.proven = reads.accepted.clone();
        }
        Err(super::Error::Unavailable.into())
    }

    fn observe_change(&self, collection: Option<&str>, id: Option<&str>, lost_grant: bool) {
        // Deciding which proof a change affects and publishing its wake must
        // serialize with promoting a candidate to the accepted read set.
        let mut reads = self.reads.lock().unwrap();
        let invalidate = lost_grant && reads.lost_grant(id);
        if invalidate || collection == Some("sessions") || reads.depends_on(collection, id) {
            self.changes.send_modify(|state| {
                if invalidate {
                    state.epoch += 1;
                }
            });
        }
    }
}

impl WatchReads {
    // A wildcard is a reason to reprove access when a new path appears. Only
    // loss of a specific grant used by the proof invalidates it permanently.
    fn lost_grant(&mut self, id: Option<&str>) -> bool {
        let Some(id) = id else { return true };
        if let Some(pending) = self.pending.as_mut() {
            if pending.lost_grants.len() >= 256 {
                return true; // bound memory and invalidate conservatively
            }
            pending.lost_grants.insert(id.to_owned());
        }
        [&self.accepted, &self.proven]
            .into_iter()
            .flatten()
            .any(|deps| deps.get("apiTokens").is_some_and(|ids| ids.contains(id)))
    }

    fn depends_on(&mut self, collection: Option<&str>, id: Option<&str>) -> bool {
        let Some(collection) = collection else {
            return true;
        };
        if [&self.accepted, &self.proven]
            .into_iter()
            .flatten()
            .any(|deps| matches_dependency(deps, collection, id))
        {
            return true;
        }
        if let Some(pending) = &mut self.pending {
            if pending.updated.len() >= 256 {
                return true;
            }
            pending
                .updated
                .insert((collection.to_owned(), id.map(str::to_owned)));
            return false;
        }
        self.proven.is_none() && self.accepted.is_none()
    }
}

#[derive(Default)]
pub(super) struct NetworkWatches(
    std::sync::Mutex<std::collections::HashMap<Option<String>, Vec<std::sync::Weak<NetworkWatch>>>>,
);
impl NetworkWatches {
    fn notify(&self, session: Option<&str>, mut update: impl FnMut(&NetworkWatch)) {
        let mut watches = self.0.lock().unwrap();
        let mut visit = |list: &mut Vec<std::sync::Weak<NetworkWatch>>| {
            list.retain(|weak| {
                if let Some(watch) = weak.upgrade() {
                    update(&watch);
                    true
                } else {
                    false
                }
            });
            !list.is_empty()
        };
        if let Some(id) = session {
            let key = Some(id.to_owned());
            if watches.get_mut(&key).is_some_and(|l| !visit(l)) {
                watches.remove(&key);
            }
        } else {
            watches.retain(|_, list| visit(list));
        }
    }
}

impl Repository {
    fn notify_root_change(&self) {
        self.changes.send_modify(|state| state.menu_revision += 1);
    }

    pub(crate) fn network_watch(&self, session: Option<&str>) -> Arc<NetworkWatch> {
        let mut watches = self.network_watches.0.lock().unwrap();
        let watch = Arc::new(NetworkWatch {
            changes: tokio::sync::watch::channel(*self.grain_session_changes.borrow()).0,
            reads: Default::default(),
        });
        watches
            .entry(session.map(str::to_owned))
            .or_default()
            .push(Arc::downgrade(&watch));
        watch
    }

    fn reset_observation(&self, ready: bool, authority_loss: bool) {
        for channel in [
            &self.changes,
            &self.grain_list_changes,
            &self.notification_list_changes,
            &self.tls_changes,
            &self.installation_changes,
        ] {
            channel.send_modify(|state| {
                state.ready = ready;
                state.epoch += 1;
            });
        }
        // For live capabilities an epoch change permanently revokes the
        // connection. Unrelated DDL wakes proofs without revoking authority.
        let authority = |state: &mut Observation| {
            state.ready = ready;
            if authority_loss {
                state.epoch += 1;
            }
        };
        self.grain_session_changes.send_modify(authority);
        self.network_watches
            .notify(None, |watch| watch.changes.send_modify(authority));
        let _ = self
            .installation_events
            .send(super::installations::InstallChange::All);
        if ready {
            self.configuration_dirty.send_replace(());
        }
        self.upload_changes.notify_all();
        self.file_changes.notify(None, ready);
    }

    pub(super) async fn observe(owner: std::sync::Weak<Self>, db: mongodb::Database) {
        let updates = notifications::PendingUpdates::default();
        tokio::select! {
            _ = updates.resolve(&owner, &db) => {},
            _ = Self::observe_stream(&owner, &db, &updates) => {},
        }
    }

    async fn observe_stream(
        owner: &std::sync::Weak<Self>,
        db: &mongodb::Database,
        updates: &notifications::PendingUpdates,
    ) {
        loop {
            let outcome = async {
                let mut stream = db.watch().await.map_err(storage_error("observe.open"))?;
                if let Some(repo) = owner.upgrade() {
                    repo.reset_observation(true, true);
                } else {
                    return Ok(());
                }
                while let Some(event) = stream
                    .try_next()
                    .await
                    .map_err(storage_error("observe.next"))?
                {
                    let collection = event.ns.as_ref().and_then(|ns| ns.coll.as_deref());
                    // begin_write and finish touch these counters to serialize
                    // authorization. Neither counter changes projected data or authority.
                    let bookkeeping = match collection {
                        Some("grains") => Some("wakeOwnershipRevision"),
                        Some("standaloneDomains") => Some("rustDelegationRevision"),
                        Some("users") => Some("rustShellWriteRevision"),
                        Some("rustShellLinkedSessions" | "rustShellStandaloneLogins") => {
                            Some("writeRevision")
                        }
                        _ => None,
                    };
                    let only_sets = |field: &str| {
                        event.operation_type == OperationType::Update
                            && event.update_description.as_ref().is_some_and(|u| {
                                u.updated_fields.len() == 1
                                    && u.updated_fields.contains_key(field)
                                    && u.removed_fields.is_empty()
                                    && u.truncated_arrays.as_ref().is_none_or(Vec::is_empty)
                            })
                    };
                    if bookkeeping.is_some_and(only_sets) {
                        continue;
                    }
                    let Some(repo) = owner.upgrade() else {
                        return Ok(());
                    };
                    // Grain lists display activity dates and unread markers. These
                    // fields do not change authority, notifications or installations.
                    let activity_only = match collection {
                        Some("grains") => changes_only(&event, |k| {
                            matches!(k, "lastUsed" | "ownerSeenAllActivity")
                        }),
                        Some("apiTokens") => changes_only(&event, |k| {
                            matches!(k, "lastUsed" | "owner.user.seenAllActivity")
                        }),
                        Some("users") => only_sets("lastActive"),
                        _ => false,
                    };
                    if activity_only {
                        if collection != Some("users") {
                            repo.notify_root_change();
                            repo.grain_list_changes.send_modify(|_| {});
                        }
                        continue;
                    }
                    if matches!(
                        event.operation_type,
                        OperationType::Rename
                            | OperationType::Drop
                            | OperationType::DropDatabase
                            | OperationType::Invalidate
                    ) {
                        // A rename can replace a watched destination even when the
                        // source is unrelated. In-flight authority proofs must retry.
                        let authority_loss = authority_collection(collection)
                            || (event.operation_type == OperationType::Rename
                                && authority_collection(
                                    event.to.as_ref().and_then(|ns| ns.coll.as_deref()),
                                ))
                            || matches!(
                                event.operation_type,
                                OperationType::Invalidate | OperationType::DropDatabase
                            );
                        repo.reset_observation(true, authority_loss);
                        continue;
                    }
                    let id = event
                        .document_key
                        .as_ref()
                        .and_then(|d| d.get_str("_id").ok());
                    if let Some(name @ ("rustShellBackups" | "rustShellLinkedSessions" | "users")) =
                        collection
                    {
                        if !repo.upload_changes.is_empty() {
                            if let Some(id) = id {
                                repo.upload_changes.notify(&format!("{name}/{id}"));
                            } else {
                                repo.upload_changes.notify_all();
                            }
                        }
                    }
                    if collection.is_none()
                        || (collection == Some("settings")
                            && id.is_none_or(|key| super::admin_config::PUBLIC.contains(&key)))
                    {
                        repo.configuration_dirty.send_replace(());
                    }
                    if authority_collection(collection) {
                        if collection == Some("sessions") {
                            if let Some(id) = id {
                                repo.session_readiness.notify(id);
                            } else {
                                repo.grain_session_changes.send_modify(|_| {});
                            }
                        } else if collection.is_none() {
                            repo.grain_session_changes.send_modify(|_| {});
                        }
                        // Session authority reads exactly one session document. Token and
                        // permission chains can be transitive, so invalidate conservatively.
                        let presentation_only =
                            event.update_description.as_ref().is_some_and(|u| {
                                u.updated_fields
                                    .keys()
                                    .chain(&u.removed_fields)
                                    .chain(u.truncated_arrays.iter().flatten().map(|a| &a.field))
                                    .all(|k| {
                                        matches!(
                                            (collection, k.as_str()),
                                            (Some("grains"), "lastUsed" | "title")
                                                | (
                                                    Some("sessions"),
                                                    "timestamp"
                                                        | "hasLoaded"
                                                        | "rustEverLoaded"
                                                        | "rustOpenAttempt"
                                                        | "rustOpenFailed"
                                                )
                                        ) || (collection == Some("sessions")
                                            && matches!(
                                                k.split('.').next(),
                                                Some("viewInfo" | "permissions")
                                            ))
                                    })
                            });
                        let lost_grant = collection == Some("apiTokens")
                            && (matches!(
                                event.operation_type,
                                OperationType::Delete | OperationType::Replace
                            ) || event.update_description.as_ref().is_some_and(|u| {
                                u.updated_fields.get_bool("revoked").unwrap_or(false)
                                    || u.updated_fields.get_bool("suspended").unwrap_or(false)
                                    || u.updated_fields.contains_key("trashed")
                            }));
                        if !presentation_only {
                            repo.network_watches.notify(
                                if collection == Some("sessions") {
                                    id
                                } else {
                                    None
                                },
                                |watch| watch.observe_change(collection, id, lost_grant),
                            );
                        }
                    }
                    let scoped = collection == Some("notifications")
                        && notifications::route(&repo.account_notices, &event, updates);
                    if !scoped && shell_collection(collection) {
                        if collection == Some("notifications") {
                            repo.changes.send_modify(|_| {});
                        } else {
                            repo.notify_root_change();
                        }
                        // Both lists use account authority, grain titles and shared token metadata.
                        if matches!(
                            collection,
                            None | Some(
                                "users" | "rustShellLinkedSessions" | "grains" | "apiTokens"
                            )
                        ) {
                            repo.grain_list_changes.send_modify(|_| {});
                            repo.notification_list_changes.send_modify(|_| {});
                        } else if matches!(collection, Some("packages" | "devpackages")) {
                            repo.grain_list_changes.send_modify(|_| {});
                        } else if collection == Some("notifications") {
                            repo.notification_list_changes.send_modify(|_| {});
                        }
                    }
                    if matches!(collection, None | Some("packages")) {
                        repo.installation_changes.send_modify(|_| {});
                    }
                    if repo.installation_events.receiver_count() > 0 {
                        if let Some(change) = install_change(collection, id, &event) {
                            let _ = repo.installation_events.send(change);
                        }
                    }
                    if collection.is_none()
                        || (collection == Some("settings") && id.is_none_or(|id| id == "tlsKeys"))
                    {
                        repo.tls_changes.send_modify(|state| state.epoch += 1);
                    }
                    if collection == Some("notifications") && notifications::bell_only(&event) {
                        continue;
                    }
                    let storage_recount = collection == Some("users")
                        && (matches!(event.operation_type, OperationType::Replace)
                            || (event.operation_type == OperationType::Insert
                                && event.full_document.as_ref().is_none_or(|d| {
                                    d.get_bool("rustShellStoragePending").unwrap_or(false)
                                }))
                            || event.update_description.as_ref().is_some_and(|u| {
                                u.updated_fields
                                    .get_bool("rustShellStoragePending")
                                    .unwrap_or(false)
                            }));
                    if storage_recount
                        || matches!(
                            collection,
                            None | Some(
                                "rustShellBackups"
                                    | "rustShellPendingGrainDeletes"
                                    | "rustShellPendingWakeAcquires"
                                    | "rustShellWakeReleases"
                                    | "rustShellPendingPowerboxResults"
                                    | "packages"
                                    | "settings"
                                    | "rustShellMaintenance"
                                    | "appIndex"
                                    | "userActions"
                                    | "notifications"
                            )
                        )
                        || (collection == Some("grains")
                            && (matches!(event.operation_type, OperationType::Replace)
                                || (event.operation_type == OperationType::Insert
                                    && event
                                        .full_document
                                        .as_ref()
                                        .is_none_or(|d| d.contains_key("rustPendingUpgrade")))
                                || event.update_description.as_ref().is_some_and(|u| {
                                    u.updated_fields.contains_key("rustUpgradeGeneration")
                                        || u.updated_fields.contains_key("rustPendingUpgrade")
                                })))
                    {
                        repo.file_changes.notify(collection, true);
                    }
                }
                Ok::<_, super::Error>(())
            }
            .await;
            if let Err(super::Error::Storage(failure)) = outcome {
                eprintln!("Rust shell observation: {failure}");
            }
            // Epochs detect a lost observation window even if false/true health
            // notifications coalesce while a snapshot is being read.
            if let Some(repo) = owner.upgrade() {
                repo.reset_observation(false, true);
            } else {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn network_watch_follows_the_latest_successful_proof() {
        let watch = NetworkWatch {
            changes: tokio::sync::watch::channel(Observation::default()).0,
            reads: Default::default(),
        };
        assert!(watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("users"), Some("alice")));
        watch
            .track(async {
                network_read("users", "admin");
                network_read("grains", "grain");
                network_read("apiTokens", "ancestor");
                Ok::<(), ()>(())
            })
            .await
            .unwrap();
        assert!(watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("apiTokens"), Some("ancestor")));
        assert!(!watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("apiTokens"), Some("unrelated")));
        assert!(!watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("users"), Some("alice")));
        assert!(watch.reads.lock().unwrap().lost_grant(Some("ancestor")));
        let epoch = watch.changes.borrow().epoch;
        watch
            .track(async {
                assert!(!watch.reads.lock().unwrap().lost_grant(Some("new-parent")));
                network_read("apiTokens", "new-parent");
                Ok::<(), ()>(())
            })
            .await
            .unwrap();
        assert_eq!(watch.changes.borrow().epoch, epoch + 1);
        watch
            .track(async {
                network_read("apiTokens", "*");
                Ok::<(), ()>(())
            })
            .await
            .unwrap();
        assert!(watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("apiTokens"), Some("new-sharing-path")));
        assert!(!watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("users"), Some("admin")));
        assert!(watch.track(async { Err::<(), ()>(()) }).await.is_err());
        assert!(watch
            .reads
            .lock()
            .unwrap()
            .depends_on(Some("users"), Some("admin")));
    }
    #[tokio::test]
    async fn network_proof_rechecks_changes_before_returning() {
        let watch = NetworkWatch {
            changes: tokio::sync::watch::channel(Observation {
                ready: true,
                ..Observation::default()
            })
            .0,
            reads: Default::default(),
        };
        let mut changes = watch.changes.subscribe();
        let calls = std::cell::Cell::new(0);
        let result = watch
            .stable_proof(&mut changes, || async {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    watch.changes.send_modify(|_| {});
                }
                Ok(calls.get())
            })
            .await
            .unwrap();
        assert_eq!(result, 2);
        // A concurrent write to a newly discovered dependency requires a new
        // mask. Changes to other IDs can be ignored once the read set is known.
        calls.set(0);
        let mask = watch
            .stable_proof(&mut changes, || async {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    assert!(!watch
                        .reads
                        .lock()
                        .unwrap()
                        .depends_on(Some("grains"), Some("target")));
                }
                assert!(!watch
                    .reads
                    .lock()
                    .unwrap()
                    .depends_on(Some("grains"), Some("other")));
                network_read("grains", "target");
                Ok(vec![calls.get() == 1])
            })
            .await
            .unwrap();
        assert_eq!(mask, [false]);
        assert_eq!(calls.get(), 2);
        let invalid = watch
            .stable_proof(&mut changes, || async {
                assert!(!watch.reads.lock().unwrap().lost_grant(Some("parent")));
                network_read("apiTokens", "parent");
                Ok(())
            })
            .await;
        assert!(invalid.is_err());
        watch
            .stable_proof(&mut changes, || async {
                network_read("apiTokens", "accepted");
                Ok(())
            })
            .await
            .unwrap();
        calls.set(0);
        let epoch = changes.borrow().epoch;
        let replaced = watch
            .stable_proof(&mut changes, || async {
                calls.set(calls.get() + 1);
                network_read("apiTokens", "candidate");
                if calls.get() == 1 {
                    watch.changes.send_modify(|_| {});
                } else {
                    watch.observe_change(Some("apiTokens"), Some("accepted"), true);
                }
                Ok(())
            })
            .await;
        assert_eq!(replaced, Err(super::super::Error::GrainUnavailable));
        assert_eq!(changes.borrow().epoch, epoch + 1);
        let unavailable = watch
            .stable_proof(&mut changes, || async {
                watch.changes.send_modify(|s| s.ready = false);
                Ok(())
            })
            .await;
        assert!(unavailable.is_err());
    }

    #[tokio::test]
    async fn hard_revocation_interrupts_a_pending_reproof() {
        let watch = NetworkWatch {
            changes: tokio::sync::watch::channel(Observation {
                ready: true,
                ..Observation::default()
            })
            .0,
            reads: Default::default(),
        };
        let mut changes = watch.changes.subscribe();
        watch
            .stable_proof(&mut changes, || async {
                network_read("apiTokens", "accepted");
                Ok(())
            })
            .await
            .unwrap();
        watch.observe_change(Some("apiTokens"), Some("accepted"), false);
        let read = std::future::pending::<Result<(), super::super::Error>>;
        let mut reproof = Box::pin(watch.stable_read(&mut changes, 0, read));
        assert!(futures::poll!(&mut reproof).is_pending());
        watch.observe_change(Some("apiTokens"), Some("accepted"), true);
        assert_eq!(
            futures::poll!(&mut reproof),
            std::task::Poll::Ready(Err(super::super::Error::GrainUnavailable))
        );
        assert!(watch.reads.lock().unwrap().pending.is_none());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn replacing_a_collection_invalidates_proofs_and_dropping_repo_stops_observation() {
        use mongodb::bson::{doc, Document};
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let mut shell = repo.changes.subscribe();
        let proof = repo.network_watch(Some("session"));
        let mut authority = proof.changes.subscribe();
        let db = repo.db.clone();
        let notes = db.collection::<Document>("notifications");
        let staging = db.collection::<Document>("staging");
        tokio::time::timeout(Duration::from_secs(10), async {
            shell.wait_for(|s| s.ready).await.unwrap();
            notes.insert_one(doc! {"_id":"old"}).await.unwrap();
            staging.insert_one(doc! {"_id":"new"}).await.unwrap();
            let initial = shell.borrow().epoch;
            let proof_epoch = authority.borrow_and_update().epoch;
            db.client()
                .database("admin")
                .run_command(doc! {
                    "renameCollection":staging.namespace().to_string(),
                    "to":notes.namespace().to_string(),"dropTarget":true
                })
                .await
                .unwrap();
            shell.wait_for(|s| s.epoch > initial).await.unwrap();
            authority.changed().await.unwrap();
            assert_eq!(authority.borrow().epoch, proof_epoch);
            db.client().database("admin").run_command(doc! {
                "renameCollection":notes.namespace().to_string(),
                "to":db.collection::<Document>("apiTokens").namespace().to_string(),"dropTarget":true
            }).await.unwrap();
            authority.wait_for(|s| s.epoch > proof_epoch).await.unwrap();
            drop(repo);
            while shell.changed().await.is_ok() {}
        })
        .await
        .unwrap();
    }

    #[test]
    fn routes_only_projection_dependencies() {
        for name in [
            "users",
            "notifications",
            "grains",
            "apiTokens",
            "userActions",
            "packages",
            "rustShellLinkedSessions",
        ] {
            assert!(shell_collection(Some(name)));
        }
        for name in [
            "settings",
            "sessions",
            "rustShellBackups",
            "rustShellPendingGrainDeletes",
        ] {
            assert!(!shell_collection(Some(name)));
        }
        assert!(shell_collection(None));
    }
}
