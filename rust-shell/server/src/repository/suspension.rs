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
        use AccountStateChange::*;
        let mut write = self.begin_admin_write(token).await?;
        let (tx, admin) = write.parts();
        if id == admin.account_id {
            return Err(Error::Invalid(
                "You cannot suspend or delete your own account here.",
            ));
        }
        let users = self.db.collection::<Document>("users");
        let mut target = users.find_one(doc!{"_id":id,"type":"account"})
            .projection(doc!{"loginCredentials":1,"nonloginCredentials":1,"suspended":1,"profile":1,"signupKey":1,"isAdmin":1,"expires":1})
            .session(&mut *tx).await.map_err(storage_error("suspend.account"))?.ok_or(Error::Invalid("Account no longer exists."))?;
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
            for (name, field) in [
                ("sessions", "userId"),
                ("rustShellLinkedSessions", "accountId"),
            ] {
                self.db
                    .collection::<Document>(name)
                    .delete_many(doc! {(field):id})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("suspend.sessions"))?;
            }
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
        if activate {
            target.remove("suspended");
        } else {
            target.insert("suspended", suspension);
        }
        let result = self.managed_user(&target, &admin.account_id);
        let admin_id = admin.account_id.clone();
        write.finish(Ok((result, admin_id))).await
    }
}
