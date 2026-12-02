//! Reserve cleanup before the first backend start. Only acknowledged starts can publish.
use crate::domain::PendingGrainDeletion;
use crate::repository::{
    app_updates::number, error::storage_error, grain_sessions::Command, login::secret,
    records::GrainDeletionRecord, writes, Error, GrainStart, Repository,
};
use futures::TryStreamExt;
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
        let actions = self.db.collection::<Document>("userActions");
        let owned = doc! {"_id":id,"userId":owner};
        let fields = doc! {"packageId":1,"appId":1,"command":1};
        let action = if publishing {
            // Uninstall/upgrade must serialize with publication. The installed
            // action itself keeps its package live under package GC.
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
        let invalid = || Error::Invalid("Invalid installed app action.");
        let package = action.get_str("packageId").map_err(|_| invalid())?;
        super::validate_id(package)?;
        let fields = doc! {"manifest.appVersion":1,"appId":1,"mountProc":1,"status":1};
        let mut selected = None;
        // Installed packages take precedence for the exact action package ID.
        for collection in ["packages", "devpackages"] {
            if let Some(row) = self
                .db
                .collection::<Document>(collection)
                .find_one(doc! {"_id":package})
                .projection(fields.clone())
                .session(&mut *tx)
                .await
                .map_err(err)?
            {
                selected = Some((row, collection != "packages"));
                break;
            }
        }
        let (pkg, dev) =
            selected.ok_or(Error::Invalid("This app package is no longer installed."))?;
        if !dev && pkg.get_str("status").ok() != Some("ready") {
            return Err(Error::Invalid("The app package is not ready."));
        }
        let app = pkg.get_str("appId").map_err(|_| invalid())?;
        if app.is_empty() || action.get("appId").is_some_and(|a| a.as_str() != Some(app)) {
            return Err(invalid());
        }
        let version = number(
            pkg.get_document("manifest")
                .ok()
                .and_then(|m| m.get("appVersion")),
        )
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(invalid)?;
        let mut command = action
            .get_document("command")
            .map_err(|_| invalid())?
            .clone();
        for (old, new) in [
            ("args", "argv"),
            ("executablePath", "deprecatedExecutablePath"),
        ] {
            if command.contains_key(new) {
                command.remove(old);
            }
        }
        let command: Command =
            mongodb::bson::deserialize_from_document(command).map_err(|_| invalid())?;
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
                if !self.account_is_invited(tx, account).await? {
                    return Err(Error::RestoreInvitationRequired);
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

                let size = reservation.get("size").cloned().unwrap_or(0.into());
                if reservation.contains_key("size") && self.quotas_configured(tx).await? {
                    self.db
                        .collection::<Document>("users")
                        .update_one(
                            doc! { "_id": owner },
                            doc! { "$inc": { "storageUsage": &size } },
                        )
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("grain.publish_size"))?;
                }
                self.db
                    .collection::<Document>("grains")
                    .insert_one(doc! {
                        "_id": grain, "userId": owner, "identityId": secret()?,
                        "packageId": &plan.start.package, "appId": &plan.app,
                        "appVersion": i64::from(plan.version), "size": size,
                        "title": title, "private": true, "lastUsed": DateTime::now()
                    })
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

    pub(crate) async fn unfinished_grain_creations(
        &self,
    ) -> Result<Vec<PendingGrainDeletion>, Error> {
        self.db
            .collection::<GrainDeletionRecord>(JOBS)
            .find(doc! {"creating":true})
            .await
            .map_err(storage_error("grain.unfinished"))?
            .map_ok(|r| PendingGrainDeletion {
                grain_id: r.id,
                owner_id: r.owner_id,
            })
            .try_collect()
            .await
            .map_err(storage_error("grain.unfinished"))
    }

    // The caller holds the same file-job lock as the creator. A stale scan can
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
