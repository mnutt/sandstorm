//! Keep account admission, credential logins, grain access and incoming shares in one transaction.
use super::{
    account_settings::credential_ids, error::storage_error, Error, ManagedUser, Repository,
};
use crate::shell_capnp::AccountStateChange;
use mongodb::bson::{doc, DateTime, Document};
use std::collections::BTreeSet;

impl Repository {
    pub(crate) async fn change_user_state(
        &self,
        token: &str,
        id: &str,
        expected: AccountStateChange,
        change: AccountStateChange,
    ) -> Result<(ManagedUser, String), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let (tx, admin) = write.parts();
        let outcome = self.apply_user_state(tx, admin, id, expected, change).await;
        write.finish(outcome).await
    }

    async fn apply_user_state(
        &self,
        tx: &mut mongodb::ClientSession,
        admin: &super::sessions::Account,
        id: &str,
        expected: AccountStateChange,
        change: AccountStateChange,
    ) -> Result<(ManagedUser, String), Error> {
        use AccountStateChange::*;
        if id == admin.account_id {
            return Err(Error::Invalid(
                "You cannot suspend or delete your own account here.",
            ));
        }
        let users = self.db.collection::<Document>("users");
        let target = users
            .find_one(doc! {"_id":id,"type":"account"})
            .projection(
                doc! {"loginCredentials":1,"nonloginCredentials":1,"suspended":1,"payments.id":1},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("suspend.account"))?
            .ok_or(Error::Invalid("Account no longer exists."))?;
        let previous = target.get_document("suspended").ok();
        let state = if previous.is_some_and(|s| s.get_bool("willDelete").unwrap_or(false)) {
            ScheduleDeletion
        } else if target.contains_key("suspended") {
            Suspend
        } else {
            Activate
        };
        if expected != state || previous.is_some_and(|s| s.get_bool("purging").unwrap_or(false)) {
            return Err(Error::Invalid(
                "The account state changed. Reload it before continuing.",
            ));
        }
        if state == change || (state == ScheduleDeletion && change == Suspend) {
            return Err(Error::Invalid("Choose a different account state."));
        }
        let activate = change == Activate;
        if !activate && !super::presentation::string(&target, "payments.id").is_empty() {
            return Err(Error::Invalid(
                "Retire this account's billing relationship before suspending it.",
            ));
        }
        let stamp = doc! {"timestamp":DateTime::now(),"admin":&admin.account_id,"accountId":id};
        let mut suspension = stamp.clone();
        suspension.insert("willDelete", change == ScheduleDeletion);
        let account_change = if activate {
            doc! {"$unset":{"suspended":1}}
        } else {
            doc! {"$set":{"suspended":&suspension},"$unset":{"services.resume.loginTokens":1}}
        };
        users
            .update_one(doc! {"_id":id}, account_change)
            .session(&mut *tx)
            .await
            .map_err(storage_error("suspend.account"))?;
        let children = if activate {
            doc! {"$unset":{"suspended":1}}
        } else {
            doc! {"$set":{"suspended":true}}
        };
        for (name, filter) in [
            ("grains", doc! {"userId":id}),
            ("apiTokens", doc! {"owner.user.accountId":id}),
        ] {
            self.db
                .collection::<Document>(name)
                .update_many(filter, children.clone())
                .session(&mut *tx)
                .await
                .map_err(storage_error("suspend.resources"))?;
        }
        if !activate {
            self.delete_views(tx, doc! {"userId":id}).await?;
            self.db
                .collection::<Document>("rustShellLinkedSessions")
                .delete_many(doc! {"accountId":id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("suspend.sessions"))?;
        }

        let login = credential_ids(&target, "loginCredentials");
        let mut owned = login.clone();
        let nonlogin = credential_ids(&target, "nonloginCredentials");
        if !nonlogin.is_empty() {
            let mut exclusive: BTreeSet<_> = nonlogin.iter().cloned().collect();
            let other_accounts = doc! {
                "_id": {"$ne": id},
                "$or": [{"loginCredentials.id": {"$in": &nonlogin}},
                        {"nonloginCredentials.id": {"$in": &nonlogin}}],
            };
            let mut cursor = users
                .find(other_accounts)
                .projection(doc! {"loginCredentials.id":1, "nonloginCredentials.id":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("suspend.ownership"))?;
            while let Some(account) = cursor
                .next(&mut *tx)
                .await
                .transpose()
                .map_err(storage_error("suspend.ownership"))?
            {
                for field in ["loginCredentials", "nonloginCredentials"] {
                    for credential in credential_ids(&account, field) {
                        exclusive.remove(&credential);
                    }
                }
            }
            owned.extend(exclusive);
        }
        let mut sources = vec![
            doc! {"suspended":{"$exists":false}},
            doc! {"suspended.accountId":id},
        ];
        if let Some(old) = previous {
            // Meteor wrote identical suspension metadata to credentials, except for willDelete.
            let mut legacy = old.clone();
            legacy.remove("willDelete");
            sources.push(doc! {"suspended":legacy});
        }
        let filter = doc! {"_id":{"$in":owned},"type":"credential","$or":sources};
        let update = if activate {
            doc! {"$unset":{"suspended":1}}
        } else {
            doc! {"$set":{"suspended":stamp}}
        };
        users
            .update_many(filter, update)
            .session(&mut *tx)
            .await
            .map_err(storage_error("suspend.credentials"))?;
        if !activate {
            users
                .update_many(
                    doc! {"_id":{"$in":login},"type":"credential"},
                    doc! {"$unset":{"services.resume.loginTokens":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("suspend.credential_sessions"))?;
        }
        let result = self.directory_detail(id, &admin.account_id, tx).await?;
        Ok((result, admin.account_id.clone()))
    }
}
