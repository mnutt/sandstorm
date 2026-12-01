//! Durable, authorized installer requests. Only their owning generation may publish.
use super::{
    error::storage_error,
    installations::{http_url, validate_package_id},
    presentation::{string, truth},
    unavailable, Error, Repository,
};
use crate::domain::VerifiedPackage;
use mongodb::{
    bson::{doc, oid::ObjectId, Document},
    options::ReadConcern,
};

#[derive(Clone, PartialEq, Eq)]
pub struct PackageJob {
    pub id: String,
    pub url: String,
    pub generation: String,
}
impl Repository {
    pub async fn check_package_upload(&self, token: &str) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            if !self.account_is_invited(tx, account).await?
                || truth(account.user.get("expires"))
                || (self.allow_uninvited
                    && matches!(string(&account.user, "plan").as_str(), "" | "free"))
            {
                return Err(Error::PackageUploadForbidden);
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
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
    pub async fn package_jobs(&self) -> Result<Vec<PackageJob>, Error> {
        Ok(self.aggregate("packages",vec![doc! {"$match":{"rustShellInstaller":{"$exists":true},"status":{"$in":["download","verify","unpack","analyze"]}}}]).await?.into_iter().map(|row| PackageJob {id:string(&row,"_id"),url:string(&row,"url"),generation:string(&row,"rustShellInstaller")}).collect())
    }
    pub async fn package_progress(
        &self,
        job: &PackageJob,
        stage: &str,
        progress: f64,
        error: Option<&str>,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("packages")
            .update_one(
                doc! {"_id":&job.id,"rustShellInstaller":&job.generation,"status":{"$ne":"ready"}},
                doc! {"$set":{"status":stage,"progress":progress,"error":error}},
            )
            .await
            .map_err(storage_error("package.progress"))?;
        Ok(())
    }
    pub async fn publish_package(
        &self,
        job: &PackageJob,
        info: &VerifiedPackage,
    ) -> Result<(), Error> {
        if info.id != job.id {
            return Err(unavailable());
        }
        let mut manifest = super::package_manifest::decode(&info.manifest)?;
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
        let outcome = async {
            let packages = self.db.collection::<Document>("packages");
            let selector = doc! {"_id":&job.id,"rustShellInstaller":&job.generation,"status":{"$in":["download","verify","unpack","analyze"]}};
            let pkg = packages.find_one(selector.clone()).session(&mut tx).await.map_err(storage_error("package.publish"))?.ok_or(Error::Invalid("Installation request is no longer active."))?;
            if (!string(&pkg,"rustShellExpectedAppId").is_empty() && string(&pkg,"rustShellExpectedAppId") != info.app_id) ||
                (pkg.contains_key("rustShellExpectedVersion") && super::app_updates::number(pkg.get("rustShellExpectedVersion")) != super::app_updates::number(manifest.get("appVersion"))) {
                return Err(Error::Invalid("The verified package does not match the app index."));
            }
            self.queue_keybase(&mut tx,&info.fingerprint).await?;
            let manifest_version = super::app_updates::number(manifest.get("appVersion")).ok_or_else(unavailable)?;
            self.extract_package_assets(&mut tx,&mut manifest).await?;
            packages.update_one(selector,doc! {"$set":{"status":"ready","progress":1,"error":null,"manifest":manifest,"appId":&info.app_id,"authorPgpKeyFingerprint":&info.fingerprint}}).session(&mut tx).await.map_err(storage_error("package.publish"))?;
            if self.db.collection::<Document>("appIndex").find_one(doc! {"_id":&info.app_id,"packageId":&info.id,"versionNumber":manifest_version}).session(&mut tx).await.map_err(storage_error("package.preinstall"))?.is_some() {
                self.db.collection::<Document>("settings").update_one(doc! {"_id":"preinstalledApps","value.appId":&info.app_id},doc! {"$set":{"value.$.status":"ready","value.$.packageId":&info.id}}).session(&mut tx).await.map_err(storage_error("package.preinstall"))?;
            }
            self.db.collection::<Document>("sessions").delete_many(doc! {"missingPackageId":&job.id}).session(&mut tx).await.map_err(storage_error("package.publish"))?;
            Ok(())
        }.await;
        match outcome {
            Ok(()) => super::writes::commit_once_more_if_unknown(&mut tx).await,
            Err(e) => {
                let _ = tx.abort_transaction().await;
                Err(e)
            }
        }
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
    ) -> Result<Vec<PackageJob>, Error> {
        let mut changes = self.installation_changes.subscribe();
        loop {
            let jobs = self.package_jobs().await?;
            if jobs != previous {
                return Ok(jobs);
            }
            changes.changed().await.map_err(|_| unavailable())?;
        }
    }
}
