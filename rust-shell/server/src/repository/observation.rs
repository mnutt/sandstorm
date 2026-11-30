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

impl Repository {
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
