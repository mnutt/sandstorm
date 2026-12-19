//! Account directory and direct grants, restricted to current administrators.
use super::{
    error::storage_error,
    presentation::{date, string, truth},
    Error, Repository,
};
use crate::shell_capnp::DirectAccess;
use mongodb::bson::{doc, Document};

pub(crate) struct ManagedUser {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub picture: String,
    pub access: DirectAccess,
    pub suspended: bool,
    pub deletion_pending: bool,
    pub purging: bool,
    pub deletion_eligible_at: String,
    pub suspension_initiator: String,
    pub demo: bool,
    pub own: bool,
    pub created: String,
    pub last_active: String,
    pub identities: Vec<super::user_directory::Identity>,
    pub effective_access: DirectAccess,
}

fn projection() -> Document {
    doc! {"profile.name":1,"profile.handle":1,"profile.picture":1,"profile.identicon":1,"isAdmin":1,"signupKey":1,"expires":1,"suspended":1}
}

pub(super) fn require_admin(user: &Document) -> Result<(), Error> {
    if user.get_bool("isAdmin").unwrap_or(false) {
        Ok(())
    } else {
        Err(Error::AdminRequired)
    }
}

impl Repository {
    pub(super) async fn begin_admin_write(
        &self,
        token: &str,
    ) -> Result<super::writes::AuthorizedTransaction, Error> {
        let mut write = self.begin_write(token).await?;
        if let Err(error) = require_admin(&write.parts().1.user) {
            return write.abort(Err(error)).await;
        }
        Ok(write)
    }

    pub(super) async fn admin_id(&self, token: &str) -> Result<String, Error> {
        let account = self.authorize(token).await?;
        require_admin(&account.user)?;
        Ok(account.account_id)
    }

    pub(super) fn managed_user(&self, row: &Document, admin: &str) -> ManagedUser {
        let id = string(row, "_id");
        let suspension = row.get_document("suspended").ok();
        let deletion_pending =
            suspension.is_some_and(|s| s.get_bool("willDelete").unwrap_or(false));
        let deadline = suspension
            .filter(|_| deletion_pending)
            .and_then(|s| s.get_datetime("timestamp").ok())
            .and_then(|t| {
                t.timestamp_millis()
                    .checked_add(super::account_purge::WEEK_MS)
            })
            .and_then(|ms| {
                mongodb::bson::DateTime::from_millis(ms)
                    .try_to_rfc3339_string()
                    .ok()
            });
        let initiator = suspension
            .and_then(|s| match s.get_str("admin") {
                Ok(admin) => Some(admin),
                Err(_) if s.get_bool("voluntary").unwrap_or(false) => Some(id.as_str()),
                Err(_) => None,
            })
            .unwrap_or_default()
            .to_owned();
        ManagedUser {
            own: id == admin,
            created: date(row.get("createdAt")),
            last_active: date(row.get("lastActive")),
            identities: Vec::new(),
            effective_access: DirectAccess::None,
            id,
            name: string(row, "profile.name"),
            handle: string(row, "profile.handle"),
            picture: self.canonical_picture(row, 32),
            suspended: row.contains_key("suspended"),
            deletion_pending,
            purging: suspension.is_some_and(|s| s.get_bool("purging").unwrap_or(false)),
            deletion_eligible_at: deadline.unwrap_or_default(),
            suspension_initiator: initiator,
            demo: row.contains_key("expires"),
            access: if row.get_bool("isAdmin").unwrap_or(false) {
                DirectAccess::Administrator
            } else if truth(row.get("signupKey")) {
                DirectAccess::Member
            } else {
                DirectAccess::None
            },
        }
    }

    pub(crate) async fn set_user_access(
        &self,
        token: &str,
        id: &str,
        expected: DirectAccess,
        access: DirectAccess,
    ) -> Result<ManagedUser, Error> {
        let mut write = self.begin_admin_write(token).await?;
        let (tx, admin) = write.parts();
        if admin.account_id == id {
            return Err(Error::Invalid(
                "You cannot change your own administrative access.",
            ));
        }
        let users = self.db.collection::<Document>("users");
        let filter = doc! {"_id":id,"type":"account"};
        let row = users
            .find_one(filter.clone())
            .projection(projection())
            .session(&mut *tx)
            .await
            .map_err(storage_error("admin.user"))?
            .ok_or(Error::Invalid("Account no longer exists."))?;
        let target = self.managed_user(&row, &admin.account_id);
        if target.suspended || target.demo {
            return Err(Error::Invalid(
                "Access can only be changed for active permanent accounts.",
            ));
        }
        if target.access != expected {
            return Err(Error::Invalid(
                "Access has changed. Reload the account before saving.",
            ));
        }
        let mut fields = doc! {"isAdmin":access == DirectAccess::Administrator};
        if access == DirectAccess::None || !truth(row.get("signupKey")) {
            fields.insert("signupKey", access != DirectAccess::None);
        }
        users
            .update_one(filter, doc! {"$set":fields})
            .session(&mut *tx)
            .await
            .map_err(storage_error("admin.access"))?;
        let updated = self.directory_detail(id, &admin.account_id, tx).await?;
        write.finish(Ok(updated)).await
    }
}
