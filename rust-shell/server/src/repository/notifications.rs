use super::{
    presentation::{string, truth},
    unavailable, Error, Repository,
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
        let (mut transaction, account) = self.begin_write(token).await?;
        let mut selector = doc! {"userId":&account.account_id};
        if let Some(key) = key {
            selector.insert("_id", key);
        }
        // Missing/foreign individual notices remain harmless no-ops, as in Meteor.
        self.db
            .collection::<Document>("notifications")
            .update_many(selector, doc! {"$set":{"isUnread":false}})
            .session(&mut transaction)
            .await
            .map_err(|_| unavailable())?;
        self.commit_write(&mut transaction, &account).await
    }

    pub async fn dismiss_notification(&self, token: &str, key: &str) -> Result<Dismissal, Error> {
        validate_key(key)?;
        let (mut transaction, account) = self.begin_write(token).await?;
        let notices = self.db.collection::<Document>("notifications");
        let outcome = async {
            let notice = notices
                .find_one(doc! {"_id":key})
                .session(&mut transaction)
                .await
                .map_err(|_| unavailable())?
                .ok_or(Error::NotFound)?;
            if string(&notice, "userId") != account.account_id {
                return Err(Error::Forbidden);
            }
            if truth(notice.get("ongoing")) || truth(notice.get("appUpdates")) {
                return Ok(Dismissal::NeedsBackendCleanup);
            }
            notices
                .delete_one(doc! {"_id":key,"userId":&account.account_id})
                .session(&mut transaction)
                .await
                .map_err(|_| unavailable())?;
            self.commit_write(&mut transaction, &account).await?;
            Ok(Dismissal::Dismissed)
        }
        .await;
        if !matches!(outcome, Ok(Dismissal::Dismissed)) {
            let _ = transaction.abort_transaction().await;
        }
        outcome
    }
}
