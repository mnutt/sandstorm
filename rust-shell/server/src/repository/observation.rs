//! One database stream, with invalidation routed by projection dependencies.
//! Deletes often carry only an ID, so collection-level routing is conservative.
use super::{storage_error, Repository};
use futures::TryStreamExt;
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Default)]
pub(crate) struct Observation {
    pub ready: bool,
    pub epoch: u64,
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
                | "devPackages"
                | "userActions"
        )
    )
}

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

pub(crate) struct NetworkWatch {
    pub changes: tokio::sync::watch::Sender<Observation>,
    reads: std::sync::Mutex<Option<Dependencies>>,
}

impl NetworkWatch {
    pub(crate) async fn track<T, E>(
        &self,
        proof: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        // While the snapshot is in flight its dependencies are unknown. A
        // concurrent change must invalidate the result even on the first read.
        *self.reads.lock().unwrap() = None;
        NETWORK_READS
            .scope(Default::default(), async {
                let result = proof.await?;
                *self.reads.lock().unwrap() = Some(NETWORK_READS.with(|r| r.take()));
                Ok(result)
            })
            .await
    }
    fn depends_on(&self, collection: Option<&str>, id: Option<&str>) -> bool {
        let reads = self.reads.lock().unwrap();
        let (Some(reads), Some(collection)) = (&*reads, collection) else {
            return true;
        };
        reads
            .get(collection)
            .is_some_and(|ids| id.is_none_or(|id| ids.contains("*") || ids.contains(id)))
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

    fn observation_health(&self, ready: bool) {
        for channel in [
            &self.changes,
            &self.tls_changes,
            &self.grain_session_changes,
            &self.installation_changes,
        ] {
            channel.send_modify(|state| {
                state.ready = ready;
                state.epoch += 1;
            });
        }
        self.network_watches.notify(None, |sender| {
            sender.changes.send_modify(|state| {
                state.ready = ready;
                state.epoch += 1;
            });
        });
        self.file_changes.send_replace(ready);
    }

    pub(super) async fn observe(self: Arc<Self>) {
        loop {
            let outcome = async {
                let mut stream = self
                    .db
                    .watch()
                    .await
                    .map_err(storage_error("observe.open"))?;
                self.observation_health(true);
                while let Some(event) = stream
                    .try_next()
                    .await
                    .map_err(storage_error("observe.next"))?
                {
                    let collection = event.ns.as_ref().and_then(|ns| ns.coll.as_deref());
                    if matches!(
                        collection,
                        None | Some(
                            "sessions"
                                | "settings"
                                | "apiTokens"
                                | "users"
                                | "grains"
                                | "rustShellLinkedSessions"
                        )
                    ) {
                        self.grain_session_changes.send_modify(|_| {});
                        // Session authority reads exactly one session document. Token and
                        // permission chains can be transitive, so invalidate conservatively.
                        let id = event
                            .document_key
                            .as_ref()
                            .and_then(|d| d.get_str("_id").ok());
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
                                                | (Some("sessions"), "timestamp" | "hasLoaded")
                                        )
                                    })
                            });
                        if !presentation_only {
                            self.network_watches.notify(
                                if collection == Some("sessions") {
                                    id
                                } else {
                                    None
                                },
                                |watch| {
                                    if collection == Some("sessions")
                                        || watch.depends_on(collection, id)
                                    {
                                        watch.changes.send_modify(|_| {});
                                    }
                                },
                            );
                        }
                    }
                    if shell_collection(collection) {
                        self.changes.send_modify(|_| {});
                    }
                    if matches!(
                        collection,
                        None | Some(
                            "packages"
                                | "userActions"
                                | "grains"
                                | "users"
                                | "settings"
                                | "rustShellLinkedSessions"
                        )
                    ) {
                        self.installation_changes.send_modify(|_| {});
                    }
                    if matches!(collection, None | Some("settings")) {
                        self.tls_changes.send_modify(|_| {});
                    }
                    if matches!(
                        collection,
                        None | Some(
                            "rustShellBackups"
                                | "rustShellPendingGrainDeletes"
                                | "rustShellWakeReleases"
                                | "packages"
                                | "settings"
                                | "rustShellMaintenance"
                                | "appIndex"
                                | "userActions"
                                | "notifications"
                        )
                    ) {
                        self.file_changes.send_replace(true);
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
            self.observation_health(false);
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
        assert!(watch.depends_on(Some("users"), Some("alice")));
        watch
            .track(async {
                network_read("users", "admin");
                network_read("grains", "grain");
                network_read("apiTokens", "ancestor");
                Ok::<(), ()>(())
            })
            .await
            .unwrap();
        assert!(watch.depends_on(Some("apiTokens"), Some("ancestor")));
        assert!(!watch.depends_on(Some("apiTokens"), Some("unrelated")));
        assert!(!watch.depends_on(Some("users"), Some("alice")));
        watch
            .track(async {
                network_read("apiTokens", "*");
                Ok::<(), ()>(())
            })
            .await
            .unwrap();
        assert!(watch.depends_on(Some("apiTokens"), Some("new-sharing-path")));
        assert!(!watch.depends_on(Some("users"), Some("admin")));
        assert!(watch.track(async { Err::<(), ()>(()) }).await.is_err());
        assert!(watch.depends_on(Some("users"), Some("admin")));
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
