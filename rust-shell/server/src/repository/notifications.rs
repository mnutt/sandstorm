use super::error::storage_error;
use super::{
    presentation::{string, truth},
    Error, Repository,
};
use mongodb::bson::{doc, Document};

#[derive(Debug, PartialEq, Eq)]
pub enum Dismissal {
    Dismissed,
    NeedsBackendCleanup,
}

fn validate_key(key: &str) -> Result<(), Error> {
    if key.is_empty() {
        Err(Error::Invalid("Invalid notification ID."))
    } else {
        Ok(())
    }
}

impl Repository {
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

    pub async fn dismiss_notification(&self, token: &str, key: &str) -> Result<Dismissal, Error> {
        validate_key(key)?;
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let notices = self.db.collection::<Document>("notifications");
        let outcome = async {
            let notice = notices
                .find_one(doc! {"_id":key})
                .session(&mut *transaction)
                .await
                .map_err(storage_error("notifications.dismiss_notification"))?
                .ok_or(Error::NotFound)?;
            if string(&notice, "userId") != account.account_id {
                return Err(Error::Forbidden);
            }
            if truth(notice.get("ongoing")) {
                return Ok(Dismissal::NeedsBackendCleanup);
            }
            if let Ok(updates) = notice.get_document("appUpdates") {
                let apps: Vec<_> = updates.keys().collect();
                self.db
                    .collection::<Document>("packages")
                    .update_many(
                        doc! {"appId":{"$in":apps},"status":"ready"},
                        doc! {"$set":{"shouldCleanup":true}},
                    )
                    .session(&mut *transaction)
                    .await
                    .map_err(storage_error("notifications.package_cleanup"))?;
            }
            notices
                .delete_one(doc! {"_id":key,"userId":&account.account_id})
                .session(&mut *transaction)
                .await
                .map_err(storage_error("notifications.dismiss_notification"))?;

            Ok(Dismissal::Dismissed)
        }
        .await;
        write.finish(outcome).await
    }
}
