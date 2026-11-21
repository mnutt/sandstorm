//! List management is distinct from permission to open or execute a grain.
use super::{presentation::truth, unavailable, Error, Repository};
use crate::read_model::GrainState;
use mongodb::{
    bson::{doc, Document},
    ClientSession,
};

fn validate_id(id: &str) -> Result<(), Error> {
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
            .map_err(|_| unavailable())?;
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
            .find_one(doc! {"_id":id,"userId":account})
            .projection(doc! {"trashed":1});
        let owned = match transaction.as_deref_mut() {
            Some(tx) => query.session(tx).await,
            None => query.await,
        }
        .map_err(|_| unavailable())?;
        let item = match owned {
            Some(owned) => Some(owned),
            None => {
                // Match the legacy menu-state lookup: an active recipient token
                // sorts before a trashed one. Revocation/suspension are not grants
                // of access and restoration never clears either restriction.
                let tokens = self.db.collection::<Document>("apiTokens");
                let query = tokens.find_one(doc! {"grainId":id,"owner.user.accountId":account,"objectId":{"$exists":false}})
                    .sort(doc! {"trashed":1}).projection(doc! {"trashed":1});
                match transaction {
                    Some(tx) => query.session(tx).await,
                    None => query.await,
                }
                .map_err(|_| unavailable())?
            }
        };
        Ok(match item {
            None => GrainState::Unavailable,
            Some(item) if truth(item.get("trashed")) => GrainState::Trashed,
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
    pub async fn restore_grain(&self, token: &str, id: &str) -> Result<(), Error> {
        validate_id(id)?;
        let (mut transaction, account) = self.begin_write(token).await?;
        let outcome = async {
            if self.grain_state_for(&account.account_id, id, Some(&mut transaction)).await? == GrainState::Unavailable {
                return Err(Error::GrainUnavailable);
            }
            self.db.collection::<Document>("grains")
                .update_one(doc! {"_id":id,"userId":&account.account_id,"trashed":{"$exists":true}}, doc! {"$unset":{"trashed":1}})
                .session(&mut transaction).await.map_err(|_| unavailable())?;
            // Restore all of this recipient's saved tokens, including self-shares,
            // without touching the owner grain or any other recipient's entries.
            self.db.collection::<Document>("apiTokens")
                .update_many(doc! {"grainId":id,"owner.user.accountId":&account.account_id,"trashed":{"$exists":true}}, doc! {"$unset":{"trashed":1}})
                .session(&mut transaction).await.map_err(|_| unavailable())?;
            self.commit_write(&mut transaction, &account).await
        }.await;
        if outcome.is_err() {
            let _ = transaction.abort_transaction().await;
        }
        outcome
    }
}
