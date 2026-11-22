//! App-index writes and update notifications share transactional package retention.
use super::{
    error::storage_error,
    installations::validate_package_id,
    presentation::{string, truth},
    unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    options::ReadConcern,
    ClientSession,
};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIndexEntry {
    pub app_id: String,
    pub package_id: String,
    pub version_number: u32,
    pub name: String,
    pub version: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl AppIndexEntry {
    pub fn validate(&self) -> Result<(), Error> {
        validate_package_id(&self.package_id)?;
        if self.app_id.is_empty()
            || !self
                .app_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::Invalid("Invalid app index identifier."));
        }
        Ok(())
    }
}
pub(super) async fn finish<T>(
    tx: &mut ClientSession,
    outcome: Result<T, Error>,
) -> Result<T, Error> {
    match outcome {
        Ok(value) => {
            super::writes::commit_once_more_if_unknown(tx).await?;
            Ok(value)
        }
        Err(e) => {
            let _ = tx.abort_transaction().await;
            Err(e)
        }
    }
}
impl Repository {
    pub async fn apply_app_index_entry(
        &self,
        base: &str,
        app: &AppIndexEntry,
    ) -> Result<(), Error> {
        app.validate()?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("app_index.write"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("app_index.write"))?;
        let outcome=async {
            let settings=self.db.collection::<Document>("settings");
            // Serialize publication with disabling updates or changing their source.
            for (id,value) in [("appUpdatesEnabled",Bson::Boolean(true)),("appIndexUrl",Bson::String(base.into()))] {
                if settings.update_one(doc! {"_id":id,"value":value},doc! {"$inc":{"rustShellRevision":1}}).session(&mut tx).await.map_err(storage_error("app_index.policy"))?.matched_count==0 {
                    return Err(Error::Invalid("App update settings changed."));
                }
            }
            let index=self.db.collection::<Document>("appIndex");
            let old=index.find_one(doc! {"_id":&app.app_id}).session(&mut tx).await.map_err(storage_error("app_index.read"))?;
            let old_version=old.as_ref().and_then(|row|number(row.get("versionNumber")));
            // Don't replace a newer catalog entry with a stale remote response.
            if old_version.is_some_and(|v|v>i64::from(app.version_number)) {return Ok(())}
            let same=old.as_ref().is_some_and(|row|string(row,"packageId")==app.package_id && number(row.get("versionNumber"))==Some(i64::from(app.version_number)));
            let mut row=mongodb::bson::serialize_to_document(&app.extra).map_err(|_|unavailable())?;
            row.extend(doc! {"_id":&app.app_id,"appId":&app.app_id,"packageId":&app.package_id,"versionNumber":i64::from(app.version_number),"name":&app.name,"version":&app.version,"hasSentNotifications":same && old.as_ref().is_some_and(|row|truth(row.get("hasSentNotifications")))});
            index.replace_one(doc! {"_id":&app.app_id},row).upsert(true).session(&mut tx).await.map_err(storage_error("app_index.write"))?;
            let used=self.db.collection::<Document>("userActions").find_one(doc! {"appId":&app.app_id}).session(&mut tx).await.map_err(storage_error("app_index.used"))?.is_some();
            let preinstalled=settings.find_one(doc! {"_id":"preinstalledApps","value.appId":&app.app_id}).session(&mut tx).await.map_err(storage_error("app_index.preinstalled"))?.is_some();
            if !(used||preinstalled) || old_version.is_some_and(|v|v>=i64::from(app.version_number)) {return Ok(())}
            let packages=self.db.collection::<Document>("packages");
            let pkg=packages.find_one(doc! {"_id":&app.package_id}).session(&mut tx).await.map_err(storage_error("app_index.package"))?;
            if pkg.as_ref().is_some_and(|pkg|string(pkg,"status")=="delete") {return Err(Error::Invalid("Package cleanup is in progress."));}
            if pkg.is_none() || pkg.as_ref().is_some_and(|pkg|string(pkg,"status")=="failed") {
                let fields=doc! {"status":"download","progress":0,"url":format!("{}/packages/{}",base.trim_end_matches('/'),app.package_id),"isAutoUpdated":true,"rustShellInstaller":ObjectId::new().to_hex(),"rustShellExpectedAppId":&app.app_id,"rustShellExpectedVersion":i64::from(app.version_number)};
                packages.update_one(doc! {"_id":&app.package_id},doc! {"$set":fields,"$unset":{"error":"","rustShellUpdateNotified":""}}).upsert(true).session(&mut tx).await.map_err(storage_error("app_index.queue"))?;
            } else {
                packages.update_one(doc! {"_id":&app.package_id},doc! {"$set":{"isAutoUpdated":true},"$inc":{"rustShellInstallRevision":1}}).session(&mut tx).await.map_err(storage_error("app_index.queue"))?;
            }
            Ok(())
        }.await;
        finish(&mut tx, outcome).await
    }
    pub async fn pending_app_notifications(&self) -> Result<Vec<String>, Error> {
        Ok(self.aggregate("packages",vec![doc! {"$match":{"status":"ready","isAutoUpdated":true,"rustShellUpdateNotified":{"$ne":true}}},doc! {"$project":{"_id":1}}]).await?.iter().map(|row|string(row,"_id")).collect())
    }
    pub async fn notify_app_update(&self, id: &str) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("app_update.notify"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("app_update.notify"))?;
        let outcome=async {
            let packages=self.db.collection::<Document>("packages");
            let Some(pkg)=packages.find_one_and_update(doc! {"_id":id,"status":"ready","isAutoUpdated":true,"rustShellUpdateNotified":{"$ne":true}},doc! {"$set":{"rustShellUpdateNotified":true},"$inc":{"rustShellInstallRevision":1}}).session(&mut tx).await.map_err(storage_error("app_update.package"))? else {return Ok(())};
            let app=string(&pkg,"appId");
            let version=pkg.get_document("manifest").ok().and_then(|m|number(m.get("appVersion"))).ok_or_else(unavailable)?;
            let index=self.db.collection::<Document>("appIndex");
            let entry=index.find_one(doc! {"_id":&app,"packageId":id,"versionNumber":version}).session(&mut tx).await.map_err(storage_error("app_update.index"))?;
            if let Some(entry)=entry {
                if !truth(entry.get("hasSentNotifications")) {
                let mut actions=self.db.collection::<Document>("userActions").find(doc! {"appId":&app,"appVersion":{"$lt":version}}).projection(doc! {"userId":1}).session(&mut tx).await.map_err(storage_error("app_update.accounts"))?;
                let mut accounts=HashSet::new();
                while actions.advance(&mut tx).await.map_err(storage_error("app_update.accounts"))? {accounts.insert(string(&actions.deserialize_current().map_err(storage_error("app_update.accounts"))?,"userId"));}
                for account in accounts {
                    // One account lock also prevents two app updates creating duplicate rows.
                    if self.db.collection::<Document>("users").update_one(doc! {"_id":&account},doc! {"$inc":{"rustShellWriteRevision":1}}).session(&mut tx).await.map_err(storage_error("app_update.account"))?.matched_count==0 {continue}
                    let notifications=self.db.collection::<Document>("notifications");
                    let path=format!("appUpdates.{app}");
                    let value=doc! {"marketingVersion":string(&entry,"version"),"packageId":id,"name":string(&entry,"name"),"version":version};
                    let fields=doc! {"timestamp":DateTime::now(),"isUnread":true,path:value.clone()};
                    if notifications.update_one(doc! {"userId":&account,"appUpdates":{"$exists":true}},doc! {"$set":fields}).session(&mut tx).await.map_err(storage_error("app_update.notify"))?.matched_count==0 {
                        notifications.insert_one(doc! {"_id":ObjectId::new().to_hex(),"userId":account,"timestamp":DateTime::now(),"isUnread":true,"appUpdates":{&app:value}}).session(&mut tx).await.map_err(storage_error("app_update.notify"))?;
                    }
                }
                }
                index.update_one(doc! {"_id":&app,"packageId":id},doc! {"$set":{"hasSentNotifications":true}}).session(&mut tx).await.map_err(storage_error("app_update.index"))?;
                self.db.collection::<Document>("settings").update_one(doc! {"_id":"preinstalledApps","value.appId":&app},doc! {"$set":{"value.$.status":"ready","value.$.packageId":id}}).session(&mut tx).await.map_err(storage_error("app_update.preinstalled"))?;
            }
            // Notifications now retain their packages, including this new version.
            packages.update_many(doc! {"appId":app,"status":"ready"},doc! {"$set":{"shouldCleanup":true}}).session(&mut tx).await.map_err(storage_error("app_update.cleanup"))?;
            Ok(())
        }.await;
        finish(&mut tx, outcome).await
    }
}
pub(super) fn number(value: Option<&Bson>) -> Option<i64> {
    match value {
        Some(Bson::Int32(v)) => Some(i64::from(*v)),
        Some(Bson::Int64(v)) => Some(*v),
        Some(Bson::Double(v)) if v.is_finite() && v.fract() == 0.0 => Some(*v as i64),
        _ => None,
    }
}
