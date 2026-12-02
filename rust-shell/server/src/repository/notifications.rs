mod lifecycle;
pub(crate) mod wake_queue;

use super::error::storage_error;
use super::{
    presentation::{at, string, truth},
    Error, Repository,
};
#[cfg(test)]
use futures::TryStreamExt;
use mongodb::bson::{doc, Document};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct WakeLock {
    pub grain: String,
    pub id: u32,
    pub token: String,
}

impl WakeLock {
    pub(super) fn from_record(grain: &str, token: &str, row: &Document) -> Result<Self, Error> {
        let id = super::app_updates::number(at(row, "objectId.wakeLockNotification"))
            .and_then(|id| u32::try_from(id).ok())
            .ok_or(Error::GrainUnavailable)?;
        Ok(Self {
            grain: grain.into(),
            id,
            token: token.into(),
        })
    }
}

fn validate_key(key: &str) -> Result<(), Error> {
    if key.is_empty() {
        Err(Error::Invalid("Invalid notification ID."))
    } else {
        Ok(())
    }
}

fn wake_filter(grain: &str, token: &str) -> Document {
    doc! {"_id":super::token_hash(token),"grainId":grain,"owner":{"frontend":mongodb::bson::Bson::Null},
    "objectId.wakeLockNotification":{"$exists":true}}
}

impl Repository {
    pub(super) async fn queue_wake_release(
        &self,
        tx: &mut mongodb::ClientSession,
        wake: &WakeLock,
    ) -> Result<(), Error> {
        self.enqueue_wake(tx, wake, false).await
    }

    async fn enqueue_wake(
        &self,
        tx: &mut mongodb::ClientSession,
        wake: &WakeLock,
        cancel: bool,
    ) -> Result<(), Error> {
        // The validated wake token supplies the identity even if an older pending row
        // was incomplete. A passive release preserves an explicit cancellation.
        let mut fields = doc! {"grain":&wake.grain,"id":i64::from(wake.id),"token":&wake.token};
        if cancel {
            fields.insert("cancel", true);
        }
        self.db
            .collection::<Document>("rustShellWakeReleases")
            .update_one(doc! {"_id":super::token_hash(&wake.token)}, doc! {"$set":fields})
            .upsert(true)
            .session(tx)
            .await
            .map_err(storage_error("wake.queue"))?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn pending_wake_releases(&self) -> Result<Vec<WakeLock>, Error> {
        self.db
            .collection::<WakeLock>("rustShellWakeReleases")
            .find(doc! {})
            .await
            .map_err(storage_error("wake.pending"))?
            .try_collect()
            .await
            .map_err(storage_error("wake.pending"))
    }

    #[cfg(test)]
    pub(crate) async fn finish_wake_release(&self, wake: &WakeLock) -> Result<(), Error> {
        self.acknowledge_wake_release(wake, false).await
    }

    pub(crate) async fn publish_wake_lock(
        &self,
        grain: &str,
        token: &str,
        caption: crate::sandstorm_capnp::util_capnp::localized_text::Reader<'_>,
    ) -> Result<(), Error> {
        let capnp::dynamic_value::Reader::Struct(value) = caption.into() else {
            unreachable!()
        };
        let caption = super::package_manifest::structure(value)
            .map_err(|_| Error::Invalid("Invalid notification caption."))?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("wake.publish"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("wake.publish"))?;
        let owner = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":grain})
            .projection(doc! {"userId":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("wake.owner"))?
            .ok_or(Error::GrainUnavailable)?;
        self.clear_wake_acquire(&mut tx, grain, token).await?;
        // Write the token so a concurrent release conflicts with publication.
        let updated = self
            .db
            .collection::<Document>("apiTokens")
            .update_one(
                wake_filter(grain, token),
                doc! {"$set":{"wakePublished":true}},
            )
            .session(&mut tx)
            .await
            .map_err(storage_error("wake.publish"))?;
        if updated.matched_count != 1 {
            return Err(Error::Forbidden);
        }
        self.db
            .collection::<Document>("notifications")
            .insert_one(doc! {
                "_id":super::token_hash(token), "ongoing":token, "grainId":grain,
                "userId":owner.get_str("userId").map_err(|_| Error::GrainUnavailable)?,
                "text":caption,"timestamp":mongodb::bson::DateTime::now(),"isUnread":true,
            })
            .session(&mut tx)
            .await
            .map_err(storage_error("wake.publish"))?;
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }

    pub(crate) async fn release_wake_lock(&self, grain: &str, token: &str) -> Result<(), Error> {
        self.remove_wake_notification(&super::token_hash(token), grain, token)
            .await
    }

    pub(crate) async fn remove_wake_notification(
        &self,
        key: &str,
        grain: &str,
        token: &str,
    ) -> Result<(), Error> {
        super::writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("wake.release"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("wake.release"))?;
            self.clear_wake_acquire(&mut tx, grain, token).await?;
            self.db
                .collection::<Document>("notifications")
                .delete_one(doc! {
                    "_id":key,"grainId":grain,"ongoing":token
                })
                .session(&mut tx)
                .await
                .map_err(storage_error("wake.release"))?;
            self.db
                .collection::<Document>("apiTokens")
                .delete_one(wake_filter(grain, token))
                .session(&mut tx)
                .await
                .map_err(storage_error("wake.release"))?;
            super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    pub async fn mark_notification_read(&self, token: &str, key: &str) -> Result<(), Error> {
        validate_key(key)?;
        self.mark_notifications_read(token, Some(key)).await
    }
    pub async fn mark_all_notifications_read(&self, token: &str) -> Result<(), Error> {
        self.mark_notifications_read(token, None).await
    }
    async fn mark_notifications_read(&self, token: &str, key: Option<&str>) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let outcome = async {
            let mut selector = doc! {"userId":&account.account_id};
            if let Some(key) = key {
                selector.insert("_id", key);
            } else {
                selector.insert("isUnread", true);
            }
            // Missing/foreign individual notices remain harmless no-ops, as in Meteor.
            self.db
                .collection::<Document>("notifications")
                .update_many(selector, doc! {"$set":{"isUnread":false}})
                .session(&mut *transaction)
                .await
                .map_err(storage_error("notifications.mark_notifications_read"))?;
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }

    pub async fn dismiss_notification(&self, token: &str, key: &str) -> Result<(), Error> {
        validate_key(key)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let notice = self
                .db
                .collection::<Document>("notifications")
                .find_one(doc! {"_id":key})
                .session(&mut *tx)
                .await
                .map_err(storage_error("notifications.dismiss_notification"))?
                .ok_or(Error::NotFound)?;
            if string(&notice, "userId") != account.account_id {
                return Err(Error::Forbidden);
            }
            if let Some(wake) = self.dismiss_notice(tx, key, &notice).await? {
                self.enqueue_wake(tx, &wake, true).await?;
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }

    /// Releasing an unsaved direct claim dismisses the notice without calling cancel().
    pub(crate) async fn release_unsaved_notification(&self, key: &str) -> Result<(), Error> {
        use std::time::Duration;
        let mut delay = Duration::from_millis(100);
        loop {
            match self.try_release_unsaved_notification(key).await {
                Err(Error::Storage(failure)) if failure.is_retryable_cleanup() => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(30));
                }
                outcome => return outcome,
            }
        }
    }

    async fn try_release_unsaved_notification(&self, key: &str) -> Result<(), Error> {
        let err = |e| storage_error("notifications.release_unsaved")(e);
        let mut tx = self.db.client().start_session().await.map_err(err)?;
        tx.start_transaction().await.map_err(err)?;
        if let Some(wake) = self.release_notification_handle(&mut tx, key, None).await? {
            self.queue_wake_release(&mut tx, &wake).await?;
        }
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }

    /// Direct saves and final releases write the same notice before deciding ownership.
    pub(super) async fn release_notification_handle(
        &self,
        tx: &mut mongodb::ClientSession,
        key: &str,
        dropped_token: Option<&str>,
    ) -> Result<Option<WakeLock>, Error> {
        let notice = self
            .db
            .collection::<Document>("notifications")
            .find_one_and_update(doc! {"_id":key}, doc! {"$inc":{"handleDropRevision":1}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("notifications.drop_handle"))?;
        let Some(notice) = notice else {
            return Ok(None);
        };
        // The temporary request authorizes an exchange. Discarding it has no drop hook.
        let mut filter = doc! {"frontendRef.notificationHandle":key,"owner.clientPowerboxRequest":{"$exists":false}};
        if let Some(id) = dropped_token {
            filter.insert("_id", doc! {"$ne":id});
        }
        let sibling = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(filter)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("notifications.handle_sibling"))?;
        if sibling.is_some() {
            return Ok(None);
        }
        self.dismiss_notice(tx, key, &notice).await
    }

    async fn dismiss_notice(
        &self,
        tx: &mut mongodb::ClientSession,
        key: &str,
        notice: &Document,
    ) -> Result<Option<WakeLock>, Error> {
        let mut release = None;
        if truth(notice.get("ongoing")) {
            let token = notice
                .get_str("ongoing")
                .map_err(|_| Error::GrainUnavailable)?;
            let grain = notice
                .get_str("grainId")
                .map_err(|_| Error::GrainUnavailable)?;
            let tokens = self.db.collection::<Document>("apiTokens");
            let filter = wake_filter(grain, token);
            if let Some(row) = tokens
                .find_one(doc! {"_id":super::token_hash(token)})
                .projection(doc! {"grainId":1,"owner":1,"objectId.wakeLockNotification":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("notifications.wake_lock"))?
            {
                if row.get_str("grainId").ok() != Some(grain)
                    || row.get_document("owner").ok()
                        != Some(&doc! {"frontend":mongodb::bson::Bson::Null})
                {
                    return Err(Error::GrainUnavailable);
                }
                let wake = WakeLock::from_record(grain, token, &row)?;
                release = Some(wake);
                tokens
                    .delete_one(filter)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("wake.release"))?;
            }
        } else if let Ok(updates) = notice.get_document("appUpdates") {
            let apps: Vec<_> = updates.keys().collect();
            self.db
                .collection::<Document>("packages")
                .update_many(
                    doc! {"appId":{"$in":apps},"status":"ready"},
                    doc! {"$set":{"shouldCleanup":true}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("notifications.package_cleanup"))?;
        }
        self.db
            .collection::<Document>("notifications")
            .delete_one(doc! {"_id":key})
            .session(tx)
            .await
            .map_err(storage_error("notifications.dismiss_notification"))?;
        Ok(release)
    }
}
