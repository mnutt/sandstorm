//! Durable, authorized installer requests. Only their owning generation may publish.
use super::{
    error::storage_error,
    installations::{http_url, validate_package_id},
    presentation::{string, truth},
    unavailable, Error, Repository,
};
use crate::domain::VerifiedPackage;
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, oid::ObjectId, DateTime, Document},
    options::ReadConcern,
};

const PENDING: [&str; 4] = ["download", "verify", "unpack", "analyze"];

#[derive(Clone, PartialEq, Eq)]
pub struct PackageJob {
    pub id: String,
    pub url: String,
    pub generation: String,
    pub upload_session: Option<String>,
}
impl Repository {
    pub async fn check_package_upload(&self, token: &str) -> Result<(), Error> {
        self.authorize_package_upload(token, None).await.map(|_| ())
    }

    /// A committed verify row owns the final package name across a shell restart.
    /// Existing pending and ready packages keep their installer and metadata.
    pub async fn reserve_package_upload(
        &self,
        token: &str,
        id: &str,
    ) -> Result<Option<PackageJob>, Error> {
        validate_package_id(id)?;
        super::writes::retry_aborted(|| self.authorize_package_upload(token, Some(id))).await
    }

    async fn authorize_package_upload(
        &self,
        token: &str,
        id: Option<&str>,
    ) -> Result<Option<PackageJob>, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            self.require_upload_account(tx,account).await?;
            let Some(id) = id else {return Ok(None)};
            let packages = self.db.collection::<Document>("packages");
            if let Some(row) = packages.find_one(doc!{"_id":id}).projection(doc!{"status":1,"url":1,"rustShellInstaller":1,"rustShellUploadSession":1})
                .session(&mut *tx).await.map_err(storage_error("package.upload"))? {
                match row.get_str("status").unwrap_or_default() {
                    "ready" => return Ok(None),
                    "download" | "verify" | "unpack" | "analyze" => {
                        if !string(&row,"url").is_empty() { return Ok(None); }
                        if !row.contains_key("rustShellInstaller") || row.contains_key("rustShellUploadSession") {
                            return Err(Error::Invalid("Another installer is processing this package. Retry after it finishes."));
                        }
                    }
                    "failed" => (),
                    _ => return Err(Error::Invalid("Package is unavailable during cleanup.")),
                }
            }
            let job = PackageJob {id:id.into(), generation:ObjectId::new().to_hex(), url:String::new(),
                upload_session:Some(super::hash(token))};
            // Longer than the save RPC deadline. Other shells can recover after an
            // owner exits between this transaction and acknowledgement of saveAs.
            let until = DateTime::from_millis(DateTime::now().timestamp_millis() + 120_000);
            packages.update_one(doc!{"_id":id},doc!{
                "$set":{"status":"verify","progress":0,"url":"","rustShellInstaller":&job.generation,
                        "rustShellUploadSession":&job.upload_session,"rustShellUploadUntil":until},
                "$setOnInsert":{"isAutoUpdated":false}, "$unset":{"error":"","rustShellUploadCleanup":""}
            }).upsert(true).session(&mut *tx).await.map_err(super::error::upsert_error("package.upload"))?;
            Ok(Some(job))
        }
        .await;
        write.finish(outcome).await
    }
    async fn require_upload_account(
        &self,
        tx: &mut mongodb::ClientSession,
        account: &super::sessions::Account,
    ) -> Result<(), Error> {
        if !self.account_is_invited(tx, account).await?
            || truth(account.user.get("expires"))
            || (self.allow_uninvited
                && matches!(string(&account.user, "plan").as_str(), "" | "free"))
        {
            return Err(Error::PackageUploadForbidden);
        }
        Ok(())
    }

    pub async fn fail_uploaded_package(
        &self,
        job: &PackageJob,
        app_id: Option<&str>,
        reason: &str,
    ) -> Result<(), Error> {
        let mut fields = doc! {"status":"failed","error":reason,"rustShellUploadCleanup":true};
        if let Some(app_id) = app_id {
            fields.insert("appId", app_id);
        }
        self.db.collection::<Document>("packages").update_one(
            doc!{"_id":&job.id,"rustShellInstaller":&job.generation,"status":{"$in":PENDING.to_vec()}},
            doc!{"$set":fields,"$unset":{"rustShellUploadSession":"","rustShellUploadUntil":""}}
        ).await.map_err(storage_error("package.upload_fail"))?;
        Ok(())
    }
    pub async fn request_package(
        &self,
        token: &str,
        id: &str,
        url: &str,
        retry: bool,
    ) -> Result<(), Error> {
        validate_package_id(id)?;
        let url = if url.is_empty() {
            String::new()
        } else {
            http_url(url)?
        };
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            if !self.account_is_invited(&mut *tx,account).await? { return Err(Error::InstallInvitationRequired); }
            let packages = self.db.collection::<Document>("packages");
            let existing = packages.find_one(doc! {"_id":id}).session(&mut *tx).await.map_err(storage_error("package.request"))?;
            if url.is_empty() && existing.as_ref().is_some_and(|pkg| string(pkg,"status")=="failed" && truth(pkg.get("rustShellUploadCleanup"))) {
                return Err(Error::Invalid("Package cleanup is in progress."));
            }
            let ready = existing.as_ref().is_some_and(|pkg| string(pkg,"status")=="ready");
            let restricted = truth(account.user.get("expires")) || (self.allow_uninvited && matches!(string(&account.user,"plan").as_str(),""|"free"));
            if !ready && restricted && !safe_demo_url(&url) { return Err(Error::PackageSourceForbidden); }
            if existing.is_none() || (retry && existing.as_ref().is_some_and(|pkg| string(pkg,"status")=="failed")) {
                let fields = doc! {"status":"download","progress":0,"url":url,"isAutoUpdated":false,"rustShellInstaller":ObjectId::new().to_hex()};
                if existing.is_none() {
                    let mut row=fields; row.insert("_id",id);
                    packages.insert_one(row).session(&mut *tx).await.map_err(storage_error("package.request"))?;
                } else {
                    packages.update_one(doc! {"_id":id,"status":"failed"},doc! {"$set":fields,"$unset":{"error":"","manifest":"","rustShellExpectedAppId":"","rustShellExpectedVersion":""}}).session(&mut *tx).await.map_err(storage_error("package.retry"))?;
                }
            }
            Ok(())
        }.await;
        write.finish(outcome).await
    }
    /// At standalone startup Meteor has relinquished all unmarked pending installs.
    pub(super) async fn adopt_classic_package_jobs(&self) -> Result<(), Error> {
        self.db
            .collection::<Document>("packages")
            .update_many(
                doc! {"rustShellInstaller":{"$exists":false},"status":{"$in":PENDING.to_vec()}},
                doc! {"$set":{"rustShellInstaller":ObjectId::new().to_hex()}},
            )
            .await
            .map_err(storage_error("package.adopt"))?;
        Ok(())
    }

    pub(super) async fn ensure_package_job_indexes(&self) -> Result<(), Error> {
        use mongodb::{options::IndexOptions, IndexModel};
        let jobs = IndexModel::builder().keys(doc!{"_id":1,"rustShellInstaller":1})
            .options(IndexOptions::builder().partial_filter_expression(
                doc!{"status":{"$in":PENDING.to_vec()},"rustShellInstaller":{"$type":"string"}}
            ).build()).build();
        let deadlines = IndexModel::builder()
            .keys(doc! {"rustShellUploadUntil":1})
            .options(IndexOptions::builder().sparse(true).build())
            .build();
        self.db
            .collection::<Document>("packages")
            .create_indexes([jobs, deadlines])
            .await
            .map_err(storage_error("indexes.package_jobs"))?;
        Ok(())
    }

    async fn pending_jobs(
        &self,
        ids: Document,
        limit: usize,
        now: DateTime,
    ) -> Result<Vec<PackageJob>, Error> {
        let rows:Vec<Document> = self.db.collection::<Document>("packages").find(doc!{
            "_id":ids,"rustShellInstaller":{"$type":"string"},"status":{"$in":PENDING.to_vec()},
            "$or":[{"rustShellUploadUntil":{"$exists":false}},{"rustShellUploadUntil":{"$lte":now}}]
        }).sort(doc!{"_id":1}).limit(limit as i64)
          .projection(doc!{"url":1,"rustShellInstaller":1,"rustShellUploadSession":1})
          .await.map_err(storage_error("package.jobs"))?.try_collect().await.map_err(storage_error("package.jobs"))?;
        Ok(rows
            .into_iter()
            .map(|row| PackageJob {
                id: string(&row, "_id"),
                url: string(&row, "url"),
                upload_session: row
                    .get_str("rustShellUploadSession")
                    .ok()
                    .map(str::to_owned),
                generation: string(&row, "rustShellInstaller"),
            })
            .collect())
    }

    #[cfg(test)]
    pub async fn package_jobs(&self) -> Result<Vec<PackageJob>, Error> {
        self.pending_jobs(doc! {"$type":"string"}, 64, DateTime::now())
            .await
    }
    pub async fn package_progress(
        &self,
        job: &PackageJob,
        stage: &str,
        progress: f64,
        error: Option<&str>,
    ) -> Result<bool, Error> {
        let changed = self.db
            .collection::<Document>("packages")
            .update_one(
                doc! {"_id":&job.id,"rustShellInstaller":&job.generation,"status":{"$in":PENDING.to_vec()}},
                doc! {"$set":{"status":stage,"progress":progress,"error":error}},
            )
            .await
            .map_err(storage_error("package.progress"))?;
        Ok(changed.matched_count == 1)
    }
    pub async fn publish_package(
        &self,
        job: &PackageJob,
        info: &VerifiedPackage,
    ) -> Result<(), Error> {
        if let Some(key) = &job.upload_session {
            let mut write = self.begin_write_with_key(key).await?;
            let (tx, account) = write.parts();
            let outcome = async {
                self.require_upload_account(tx, account).await?;
                self.publish_package_in(tx, job, info).await
            }
            .await;
            return write.finish(outcome).await;
        }
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("package.publish"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("package.publish"))?;
        let outcome = self.publish_package_in(&mut tx, job, info).await;
        match outcome {
            Ok(()) => super::writes::commit_once_more_if_unknown(&mut tx).await,
            Err(e) => {
                let _ = tx.abort_transaction().await;
                Err(e)
            }
        }
    }
    async fn publish_package_in(
        &self,
        tx: &mut mongodb::ClientSession,
        job: &PackageJob,
        info: &VerifiedPackage,
    ) -> Result<(), Error> {
        if info.id != job.id {
            return Err(unavailable());
        }
        let mut manifest = super::package_manifest::decode(&info.manifest)?;
        let packages = self.db.collection::<Document>("packages");
        let selector = doc! {"_id":&job.id,"rustShellInstaller":&job.generation,"status":{"$in":["download","verify","unpack","analyze"]}};
        let pkg = packages
            .find_one(selector.clone())
            .session(&mut *tx)
            .await
            .map_err(storage_error("package.publish"))?
            .ok_or(Error::Invalid("Installation request is no longer active."))?;
        if (!string(&pkg, "rustShellExpectedAppId").is_empty()
            && string(&pkg, "rustShellExpectedAppId") != info.app_id)
            || (pkg.contains_key("rustShellExpectedVersion")
                && super::app_updates::number(pkg.get("rustShellExpectedVersion"))
                    != super::app_updates::number(manifest.get("appVersion")))
        {
            return Err(Error::Invalid(
                "The verified package does not match the app index.",
            ));
        }
        self.queue_keybase(&mut *tx, &info.fingerprint).await?;
        let manifest_version =
            super::app_updates::number(manifest.get("appVersion")).ok_or_else(unavailable)?;
        self.extract_package_assets(&mut *tx, &mut manifest).await?;
        packages.update_one(selector,doc! {"$set":{"status":"ready","progress":1,"error":null,"manifest":manifest,"appId":&info.app_id,"authorPgpKeyFingerprint":&info.fingerprint},"$unset":{"rustShellUploadSession":"","rustShellUploadUntil":"","rustShellUploadCleanup":""}}).session(&mut *tx).await.map_err(storage_error("package.publish"))?;
        if self
            .db
            .collection::<Document>("appIndex")
            .find_one(
                doc! {"_id":&info.app_id,"packageId":&info.id,"versionNumber":manifest_version},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("package.preinstall"))?
            .is_some()
        {
            self.db
                .collection::<Document>("settings")
                .update_one(
                    doc! {"_id":"preinstalledApps","value.appId":&info.app_id},
                    doc! {"$set":{"value.$.status":"ready","value.$.packageId":&info.id}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("package.preinstall"))?;
        }
        self.db
            .collection::<Document>("sessions")
            .delete_many(doc! {"missingPackageId":&job.id})
            .session(&mut *tx)
            .await
            .map_err(storage_error("package.publish"))?;
        Ok(())
    }
    pub async fn ip_blacklist(&self) -> Result<String, Error> {
        Ok(self
            .find("settings", doc! {"_id":"ipBlacklist"})
            .await?
            .map(|row| {
                row.get_str("value")
                    .map(str::to_owned)
                    .map_err(|_| super::unavailable())
            })
            .transpose()?
            .unwrap_or_else(|| super::schema::PRIVATE_NETWORKS.to_owned()))
    }
}
fn safe_demo_url(url: &str) -> bool {
    url.is_empty()
        || [
            "http://sandstorm.io/",
            "https://sandstorm.io/",
            "https://alpha-j7uny7u376jnimcsx34c.sandstorm.io/",
            "https://app-index.sandstorm.io/",
        ]
        .iter()
        .any(|prefix| url.starts_with(prefix))
}
impl Repository {
    pub async fn wait_for_package_jobs(
        &self,
        previous: &[PackageJob],
        limit: usize,
        after: &str,
    ) -> Result<Vec<PackageJob>, Error> {
        let mut changes = self.installation_changes.subscribe();
        loop {
            let now = DateTime::now();
            let ids: Vec<_> = previous.iter().map(|job| job.id.as_str()).collect();
            let mut jobs = if ids.is_empty() {
                Vec::new()
            } else {
                self.pending_jobs(doc! {"$in":ids.clone()}, limit, now)
                    .await?
            };
            if jobs.len() < limit {
                jobs.extend(
                    self.pending_jobs(
                        doc! {"$gt":after,"$nin":ids.clone()},
                        limit - jobs.len(),
                        now,
                    )
                    .await?,
                );
                if !after.is_empty() && jobs.len() < limit {
                    jobs.extend(
                        self.pending_jobs(
                            doc! {"$lte":after,"$type":"string","$nin":ids},
                            limit - jobs.len(),
                            now,
                        )
                        .await?,
                    );
                }
                jobs.sort_by(|a, b| a.id.cmp(&b.id));
            }
            if jobs != previous {
                return Ok(jobs);
            }
            // A crashed upload owner cannot emit a wakeup when its reservation expires.
            let next = self
                .db
                .collection::<Document>("packages")
                .find_one(
                    doc! {"status":{"$in":PENDING.to_vec()},"rustShellUploadUntil":{"$gt":now}},
                )
                .sort(doc! {"rustShellUploadUntil":1})
                .projection(doc! {"rustShellUploadUntil":1})
                .await
                .map_err(storage_error("package.upload_deadline"))?;
            let deadline =
                next.and_then(|row| row.get_datetime("rustShellUploadUntil").ok().copied());
            if let Some(deadline) = deadline {
                let remaining = (deadline.timestamp_millis() - DateTime::now().timestamp_millis())
                    .max(0) as u64;
                tokio::select! {
                    changed=changes.changed()=>changed.map_err(|_| unavailable())?,
                    _=tokio::time::sleep(std::time::Duration::from_millis(remaining))=>(),
                }
            } else {
                changes.changed().await.map_err(|_| unavailable())?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
