//! Reserve cleanup before the first backend start. Only acknowledged starts can publish.
use crate::repository::{
    app_updates::number, error::storage_error, grain_sessions::Command, login::secret, writes,
    Error, GrainStart, Repository,
};
use mongodb::{
    bson::{doc, DateTime, Document},
    ClientSession,
};

const JOBS: &str = "rustShellPendingGrainDeletes";
#[derive(PartialEq, Eq)]
pub(crate) struct GrainCreation {
    pub start: GrainStart,
    app: String,
    version: u32,
    mount_action: Option<String>,
}

impl Repository {
    pub(crate) fn new_grain_id() -> Result<String, Error> {
        crate::repository::random_id(22).map_err(|_| Error::Unavailable)
    }

    async fn creation_action(
        &self,
        tx: &mut ClientSession,
        owner: &str,
        id: &str,
        grain: &str,
        publishing: bool,
    ) -> Result<GrainCreation, Error> {
        let err = |e| storage_error("grain.create_action")(e);
        let invalid = || Error::Invalid("Invalid app action.");
        let mounts = self.db.collection::<Document>("devpackages");
        let (action, pkg, dev) = if let Some(key) = id.strip_prefix("dev:") {
            let mut parts = key.split(':');
            let mount = parts.next().ok_or_else(invalid)?;
            super::validate_id(mount)?;
            let index: i32 = parts
                .next()
                .and_then(|part| part.parse().ok())
                .filter(|index| *index >= 0)
                .ok_or_else(invalid)?;
            let pkg = mounts
                .find_one(doc! {"_id":mount})
                .projection(
                    doc! {"appId":1,"manifest.appVersion":1,"manifest.actions":{"$slice":[index,1]},"mountProc":1,
                    "timestamp":1,"rustViewRevision":1,"rustMountId":1},
                )
                .session(&mut *tx)
                .await
                .map_err(err)?
                .ok_or(Error::GrainUnavailable)?;
            if crate::repository::lists::dev_action_key(&pkg, i64::from(index)) != id {
                return Err(Error::GrainUnavailable);
            }
            let action = pkg
                .get_document("manifest")
                .ok()
                .and_then(|m| m.get_array("actions").ok())
                .and_then(|a| a.first())
                .and_then(|a| a.as_document())
                .filter(|a| {
                    a.get_document("input")
                        .is_ok_and(|i| i.contains_key("none"))
                })
                .ok_or(Error::GrainUnavailable)?
                .clone();
            (action, pkg, true)
        } else {
            let actions = self.db.collection::<Document>("userActions");
            let owned = doc! {"_id":id,"userId":owner};
            let fields = doc! {"packageId":1,"appId":1,"command":1};
            let action = if publishing {
                // Serialize with uninstall and upgrade while the action keeps its package live.
                actions
                    .find_one_and_update(owned, doc! {"$inc":{"rustShellCreateRevision":1}})
                    .projection(fields)
                    .session(&mut *tx)
                    .await
            } else {
                actions
                    .find_one(owned)
                    .projection(fields)
                    .session(&mut *tx)
                    .await
            }
            .map_err(err)?
            .ok_or(Error::GrainUnavailable)?;
            let package = action.get_str("packageId").map_err(|_| invalid())?;
            let pkg = self
                .db
                .collection::<Document>("packages")
                .find_one(doc! {"_id":package})
                .projection(doc! {"manifest.appVersion":1,"appId":1,"status":1})
                .session(&mut *tx)
                .await
                .map_err(err)?
                .ok_or(Error::Invalid("This app package is no longer installed."))?;
            if pkg.get_str("status").ok() != Some("ready") {
                return Err(Error::Invalid("The app package is not ready."));
            }
            (action, pkg, false)
        };
        let package = pkg.get_str("_id").map_err(|_| invalid())?;
        super::validate_id(package)?;
        let app = pkg.get_str("appId").map_err(|_| invalid())?;
        if app.is_empty() || (!dev && action.get("appId").is_some_and(|a| a.as_str() != Some(app)))
        {
            return Err(invalid());
        }
        if publishing {
            // A first mount also changes selection when there was no devpackages row to lock.
            crate::repository::dev_packages::fence_publication(&self.db, tx, app).await?;
        }
        let selected = mounts
            .find_one(doc! {"appId":app})
            .sort(doc! {"_id":1})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(err)?;
        let selected = selected.as_ref().and_then(|row| row.get_str("_id").ok());
        if selected != dev.then_some(package) {
            return Err(Error::GrainUnavailable);
        }
        let version = number(
            pkg.get_document("manifest")
                .ok()
                .and_then(|m| m.get("appVersion")),
        )
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(invalid)?;
        let command = Command::read(action.get_document("command").map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        if command.executable.is_empty() && command.argv.first().is_none_or(String::is_empty) {
            return Err(invalid());
        }
        Ok(GrainCreation {
            start: GrainStart {
                generation: 0,
                grain: grain.into(),
                owner: owner.into(),
                package: package.into(),
                command,
                dev,
                mount_proc: dev && pkg.get_bool("mountProc").unwrap_or(false),
            },
            app: app.into(),
            mount_action: dev.then(|| id.to_owned()),
            version,
        })
    }

    pub(crate) async fn reserve_grain_creation(
        &self,
        token: &str,
        action: &str,
        grain: &str,
    ) -> Result<GrainCreation, Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(token).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                self.check_restore_policy(tx, account).await?;
                let owner = &account.account_id;
                let plan = self
                    .creation_action(tx, owner, action, grain, false)
                    .await?;
                let jobs = self.db.collection::<Document>(JOBS);
                let existing = self
                    .db
                    .collection::<Document>("grains")
                    .find_one(doc! { "_id": grain })
                    .projection(doc! { "_id": 1 })
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain.reserve"))?;
                if existing.is_some() {
                    return Err(Error::Unavailable);
                }
                jobs.insert_one(doc! {
                    "_id": grain, "ownerId": owner, "creating": true, "created": DateTime::now()
                })
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain.reserve"))?;
                Ok(plan)
            }
            .await;
            write.finish(outcome).await
        })
        .await
    }

    pub(crate) async fn publish_grain_creation(
        &self,
        token: &str,
        action: &str,
        title: &str,
        plan: &GrainCreation,
    ) -> Result<(), Error> {
        writes::retry_aborted(|| async {
            let mut write = self.begin_write(token).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                let owner = &account.account_id;
                let grain = &plan.start.grain;
                if owner != &plan.start.owner {
                    return Err(Error::Unauthorized);
                }
                let current = self.creation_action(tx, owner, action, grain, true).await?;
                if &current != plan {
                    return Err(Error::Invalid(
                        "The app action changed during grain creation.",
                    ));
                }

                let reservation = self
                    .db
                    .collection::<Document>(JOBS)
                    .find_one_and_delete(doc! { "_id": grain, "ownerId": owner, "creating": true })
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain.publish"))?
                    .ok_or(Error::GrainUnavailable)?;

                // The reserved slot has been consumed in this transaction. Recheck
                // current limits before charging this grain's own initial measurement.
                self.check_restore_policy(tx, account).await?;
                let mut row = doc! {
                    "_id": grain, "userId": owner, "identityId": secret()?,
                    "packageId": &plan.start.package, "appId": &plan.app,
                    "appVersion": i64::from(plan.version),
                    "title": title, "private": true, "lastUsed": DateTime::now()
                };
                if let Some(size) = reservation.get("size") {
                    self.account_grain_size(tx, owner, Some(&mongodb::bson::Bson::Int32(0)), size)
                        .await?;
                    row.insert("size", size.clone());
                } else {
                    self.request_storage_recount(tx, owner).await?;
                }
                self.db
                    .collection::<Document>("grains")
                    .insert_one(row)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain.publish"))?;
                Ok(())
            }
            .await;
            write.finish(outcome).await
        })
        .await
    }

    // The caller holds the backend creation guard. A stale scan can
    // only update an existing reservation; publication already removed its own.
    pub(crate) async fn abandon_grain_creation(
        &self,
        grain: &str,
        owner: &str,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>(JOBS)
            .update_one(
                doc! {"_id":grain,"ownerId":owner,"creating":true},
                doc! {"$unset":{"creating":1}},
            )
            .await
            .map_err(storage_error("grain.abandon"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
