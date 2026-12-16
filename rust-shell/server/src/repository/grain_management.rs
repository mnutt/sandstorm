//! List management is distinct from permission to open or execute a grain.
mod activity_read;
mod creation;
use super::error::storage_error;
use super::{presentation::truth, Error, Repository};
use crate::read_model::GrainState;
use mongodb::{
    bson::{doc, DateTime, Document},
    ClientSession,
};

pub(super) fn validate_id(id: &str) -> Result<(), Error> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Err(Error::Invalid("Invalid grain action."))
    } else {
        Ok(())
    }
}
impl Repository {
    pub async fn grain_owner_for_restart(&self, token: &str, id: &str) -> Result<String, Error> {
        validate_id(id)?;
        let account = self.authorize(token).await?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":id,"userId":&account.account_id})
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("grain_management.grain_owner_for_restart"))?;
        if grain.is_none() {
            return Err(Error::GrainOwnerRequired);
        }
        self.authorize(token).await?;
        Ok(account.account_id)
    }

    async fn grain_state_for(
        &self,
        account: &str,
        id: &str,
        mut transaction: Option<&mut ClientSession>,
    ) -> Result<GrainState, Error> {
        let grains = self.db.collection::<Document>("grains");
        let query = grains
            .find_one(doc! {"_id":id})
            .projection(doc! {"userId":1, "trashed":1, "suspended":1});
        let grain = match transaction.as_deref_mut() {
            Some(tx) => query.session(tx).await,
            None => query.await,
        }
        .map_err(storage_error("grain_management.grain_state_for"))?;
        if let Some(row) = grain
            .as_ref()
            .filter(|g| g.get_str("userId").ok() == Some(account))
        {
            return Ok(if truth(row.get("trashed")) {
                GrainState::Trashed
            } else {
                GrainState::Active
            });
        }
        // A fresh grant takes precedence over earlier trashed entries.
        // Only report owner trash to a recipient with a current list entry.
        let tokens = self.db.collection::<Document>("apiTokens");
        if grain.is_some_and(|g| truth(g.get("trashed")) && !truth(g.get("suspended"))) {
            let mut filter = Self::active_share_filter(id, DateTime::now());
            filter.insert("owner.user.accountId", account);
            let query = tokens.find_one(filter).projection(doc! {"_id":1});
            let active = match transaction.as_deref_mut() {
                Some(tx) => query.session(tx).await,
                None => query.await,
            }
            .map_err(storage_error("grain_management.active_recipient"))?;
            if active.is_some() {
                return Ok(GrainState::OwnerTrashed);
            }
        }
        // Revoked entries still belong to the list until explicitly removed.
        let query = tokens
            .find_one(
                doc! {"grainId":id,"owner.user.accountId":account,"objectId":{"$exists":false}},
            )
            .sort(doc! {"trashed":1})
            .projection(doc! {"trashed":1});
        let entry = match transaction {
            Some(tx) => query.session(tx).await,
            None => query.await,
        }
        .map_err(storage_error("grain_management.grain_state_for"))?;
        Ok(match entry {
            None => GrainState::Unavailable,
            Some(row) if truth(row.get("trashed")) => GrainState::Trashed,
            Some(_) => GrainState::Active,
        })
    }
    pub async fn grain_state(&self, token: &str, id: &str) -> Result<GrainState, Error> {
        validate_id(id)?;
        let account = self.authorize(token).await?;
        let state = self.grain_state_for(&account.account_id, id, None).await?;
        self.authorize(token).await?;
        Ok(state)
    }
    /// Owner trash fences the current supervisor in the same write that removes its sessions.
    pub async fn trash_grain(&self, token: &str, id: &str) -> Result<(), Error> {
        validate_id(id)?;
        super::writes::retry_aborted(|| self.trash_grain_once(token, id)).await
    }

    async fn trash_grain_once(&self, token: &str, id: &str) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let outcome = async {
            if self.grain_state_for(&account.account_id, id, Some(&mut *transaction)).await?
                == GrainState::Unavailable {
                return Err(Error::GrainUnavailable);
            }
            let grains = self.db.collection::<Document>("grains");
            let owned = grains.find_one(doc! {"_id":id,"userId":&account.account_id})
                .projection(doc! {"trashed":1, "rustUpgradeGeneration":1}).session(&mut *transaction)
                .await.map_err(storage_error("grain_management.trash_grain"))?;
            let now = DateTime::now();
            if let Some(grain) = &owned {
                let fields = if let Some(trashed) = grain.get("trashed") {
                    // Repeated trash preserves the original deadline and shutdown generation.
                    doc! {"trashed":trashed}
                } else {
                    let generation = super::installation_upgrade::upgrade_generation(grain)?
                        .checked_add(1).ok_or_else(super::unavailable)?;
                    doc! {"trashed":now,"rustPendingUpgrade":true,"rustUpgradeGeneration":i64::from(generation)}
                };
                grains.update_one(doc! {"_id":id,"userId":&account.account_id}, doc! {"$set":fields})
                    .session(&mut *transaction).await.map_err(storage_error("grain_management.trash_grain"))?;
            }
            self.db.collection::<Document>("apiTokens")
                .update_many(doc! {"grainId":id,"owner.user.accountId":&account.account_id,"trashed":{"$exists":false}},
                    doc! {"$set":{"trashed":now}})
                .session(&mut *transaction).await.map_err(storage_error("grain_management.trash_grain"))?;
            let sessions = if owned.is_some() { doc! {"grainId":id} }
                else { doc! {"grainId":id,"userId":&account.account_id,"rustShellSession":true} };
            self.delete_views(transaction, sessions).await?;

            Ok(owned.is_some_and(|grain| !grain.contains_key("trashed")))
        }.await;
        if write.finish(outcome).await? {
            self.file_changes.notify(Some("grains"), true);
        }
        Ok(())
    }

    pub async fn restore_grain(&self, token: &str, id: &str) -> Result<(), Error> {
        validate_id(id)?;
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let outcome = async {
            if self.grain_state_for(&account.account_id, id, Some(&mut *transaction)).await? == GrainState::Unavailable {
                return Err(Error::GrainUnavailable);
            }
            // Keep the shutdown marker across restore. Launches wait for cleanup to
            // pin the old supervisor and advance the backend generation.
            self.db.collection::<Document>("grains")
                .update_one(doc! {"_id":id,"userId":&account.account_id,"trashed":{"$exists":true}}, doc! {"$unset":{"trashed":1}})
                .session(&mut *transaction).await.map_err(storage_error("grain_management.restore_grain"))?;
            // Restore all of this recipient's saved tokens, including self-shares,
            // without touching the owner grain or any other recipient's entries.
            self.db.collection::<Document>("apiTokens")
                .update_many(doc! {"grainId":id,"owner.user.accountId":&account.account_id,"trashed":{"$exists":true}}, doc! {"$unset":{"trashed":1}})
                .session(&mut *transaction).await.map_err(storage_error("grain_management.restore_grain"))?;
            Ok(())
        }.await;
        write.finish(outcome).await
    }
}
