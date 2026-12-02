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
use std::collections::{HashMap, HashSet};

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
    #[cfg(test)]
    pub async fn apply_app_index_entry(
        &self,
        base: &str,
        app: &AppIndexEntry,
    ) -> Result<(), Error> {
        self.apply_app_index(base, std::slice::from_ref(app)).await
    }

    pub async fn apply_app_index(&self, base: &str, apps: &[AppIndexEntry]) -> Result<(), Error> {
        for app in apps {
            app.validate()?;
        }
        for chunk in apps.chunks(64) {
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
            let result = self.apply_catalog_batch(&mut tx, base, chunk).await;
            finish(&mut tx, result).await?;
        }
        Ok(())
    }

    async fn apply_catalog_batch(
        &self,
        tx: &mut ClientSession,
        base: &str,
        apps: &[AppIndexEntry],
    ) -> Result<(), Error> {
        let settings = self.db.collection::<Document>("settings");
        // A single pair of writes fences the whole batch against a concurrent policy change.
        for (id, value) in [
            ("appUpdatesEnabled", Bson::Boolean(true)),
            ("appIndexUrl", Bson::String(base.into())),
        ] {
            if settings
                .update_one(
                    doc! {"_id":id,"value":value},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("app_index.policy"))?
                .matched_count
                == 0
            {
                return Err(Error::Invalid("App update settings changed."));
            }
        }
        let ids: Vec<_> = apps.iter().map(|app| app.app_id.as_str()).collect();
        let index = self.db.collection::<Document>("appIndex");
        let mut cursor = index
            .find(doc! {"_id":{"$in":&ids}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("app_index.read"))?;
        let mut previous = HashMap::new();
        while let Some(row) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("app_index.read"))?
        {
            previous.insert(string(&row, "_id"), row);
        }
        let used: HashSet<_> = self
            .db
            .collection::<Document>("userActions")
            .distinct("appId", doc! {"appId":{"$in":ids}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("app_index.used"))?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        let defaults = settings
            .find_one(doc! {"_id":"preinstalledApps"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("app_index.preinstalled"))?;
        for app in apps {
            let old = previous.get(&app.app_id);
            let version = i64::from(app.version_number);
            let old_version = old.and_then(|row| number(row.get("versionNumber")));
            if old_version.is_some_and(|v| v > version) {
                continue;
            }
            let same = old_version == Some(version)
                && old.is_some_and(|row| {
                    row.get_str("packageId").ok() == Some(app.package_id.as_str())
                });
            let sent = same && old.is_some_and(|row| truth(row.get("hasSentNotifications")));
            let mut row =
                mongodb::bson::serialize_to_document(&app.extra).map_err(|_| unavailable())?;
            row.extend(doc! {"_id":&app.app_id,"appId":&app.app_id,"packageId":&app.package_id,"versionNumber":version,"name":&app.name,"version":&app.version,"hasSentNotifications":sent});
            if old != Some(&row) {
                index
                    .replace_one(doc! {"_id":&app.app_id}, &row)
                    .upsert(true)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("app_index.write"))?;
                previous.insert(app.app_id.clone(), row);
            }
            let default = defaults
                .as_ref()
                .and_then(|d| d.get_array("value").ok())
                .into_iter()
                .flatten()
                .filter_map(Bson::as_document)
                .find(|d| d.get_str("appId").ok() == Some(app.app_id.as_str()));
            if default.is_none() && !used.contains(&app.app_id) {
                continue;
            }
            let packages = self.db.collection::<Document>("packages");
            let key = doc! {"_id":&app.package_id};
            let pkg = packages.find_one(key.clone()).projection(doc! {"status":1,"appId":1,"manifest.appVersion":1,"isAutoUpdated":1,"rustShellCatalogRetryAfter":1})
                .session(&mut *tx).await.map_err(storage_error("app_index.package"))?;
            let status = pkg.as_ref().and_then(|p| p.get_str("status").ok());
            if status == Some("delete") {
                continue;
            }
            if status == Some("ready")
                && default.is_some_and(|d| {
                    d.get_str("packageId").ok() != Some(&app.package_id)
                        || d.get_str("status").ok() != Some("ready")
                })
            {
                self.attach_ready_default(tx, app, pkg.as_ref().unwrap())
                    .await?;
            }
            if pkg.is_none() || status == Some("failed") {
                let now = DateTime::now();
                if pkg
                    .as_ref()
                    .and_then(|p| p.get_datetime("rustShellCatalogRetryAfter").ok())
                    .is_some_and(|at| *at > now)
                {
                    continue;
                }
                let auto_update = !same
                    || used.contains(&app.app_id)
                    || pkg.as_ref().is_some_and(|p| truth(p.get("isAutoUpdated")));
                let fields = doc! {"status":"download","progress":0,"url":format!("{}/packages/{}",base.trim_end_matches('/'),app.package_id),"isAutoUpdated":auto_update,"rustShellInstaller":ObjectId::new().to_hex(),"rustShellExpectedAppId":&app.app_id,"rustShellExpectedVersion":version,"rustShellCatalogRetryAfter":DateTime::from_millis(now.timestamp_millis()+60*60*1000)};
                packages
                    .update_one(
                        key,
                        doc! {"$set":fields,"$unset":{"error":"","rustShellUpdateNotified":""}},
                    )
                    .upsert(true)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("app_index.queue"))?;
            } else if !same {
                packages.update_one(key,doc! {"$set":{"isAutoUpdated":true},"$inc":{"rustShellInstallRevision":1},"$unset":{"rustShellUpdateNotified":""}})
                    .session(&mut *tx).await.map_err(storage_error("app_index.queue"))?;
            }
        }
        Ok(())
    }
    async fn attach_ready_default(
        &self,
        tx: &mut ClientSession,
        app: &AppIndexEntry,
        package: &Document,
    ) -> Result<(), Error> {
        let version = package
            .get_document("manifest")
            .ok()
            .and_then(|m| number(m.get("appVersion")));
        if string(package, "appId") != app.app_id || version != Some(i64::from(app.version_number))
        {
            return Err(Error::Invalid(
                "The installed package does not match the app index.",
            ));
        }
        let selected = doc! {"appId":&app.app_id,"$or":[{"status":{"$ne":"ready"}},{"packageId":{"$ne":&app.package_id}}]};
        let updated = self
            .db
            .collection::<Document>("settings")
            .update_one(
                doc! {"_id":"preinstalledApps","value":{"$elemMatch":selected}},
                doc! {"$set":{"value.$.status":"ready","value.$.packageId":&app.package_id}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("app_index.preinstalled"))?;
        if updated.modified_count > 0 {
            // Serialize the new reference with package cleanup.
            self.db
                .collection::<Document>("packages")
                .update_one(
                    doc! {"_id":&app.package_id},
                    doc! {"$inc":{"rustShellInstallRevision":1}},
                )
                .session(tx)
                .await
                .map_err(storage_error("app_index.package"))?;
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::test_replica::fixture;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn unchanged_catalog_retries_used_package_under_source_and_version_fences() {
        let (_dir, _mongo, repo) = fixture().await;
        let base = "https://index.example.test";
        let settings = repo.db.collection::<Document>("settings");
        settings
            .insert_many([
                doc! {"_id":"appUpdatesEnabled","value":true},
                doc! {"_id":"appIndexUrl","value":base},
            ])
            .await
            .unwrap();
        let mut apps:Vec<AppIndexEntry> = (0..8).map(|i| serde_json::from_value(serde_json::json!({
            "appId":format!("app{i}"), "packageId":format!("{i:032x}"), "versionNumber":2,"version":"2","name":"Test"
        })).unwrap()).collect();
        repo.apply_app_index(base, &apps).await.unwrap();
        assert_eq!(
            number(
                settings
                    .find_one(doc! {"_id":"appIndexUrl"})
                    .await
                    .unwrap()
                    .unwrap()
                    .get("rustShellRevision")
            ),
            Some(1)
        );
        let id = apps[0].package_id.clone();
        let key = doc! {"_id":&id};
        repo.db
            .collection::<Document>("userActions")
            .insert_one(doc! {"appId":"app0","appVersion":1})
            .await
            .unwrap();
        repo.apply_app_index(base, &apps).await.unwrap();
        let packages = repo.db.collection::<Document>("packages");
        let queued = packages.find_one(key.clone()).await.unwrap().unwrap();
        assert!(queued.get_bool("isAutoUpdated").unwrap());
        packages
            .update_one(key.clone(), doc! {"$set":{"status":"failed"}})
            .await
            .unwrap();
        repo.apply_app_index(base, &apps).await.unwrap();
        assert_eq!(
            packages
                .find_one(key.clone())
                .await
                .unwrap()
                .unwrap()
                .get_str("status")
                .unwrap(),
            "failed"
        );
        packages
            .update_one(
                key.clone(),
                doc! {"$unset":{"rustShellCatalogRetryAfter":""}},
            )
            .await
            .unwrap();
        apps[0].version_number = 1;
        repo.apply_app_index(base, &apps).await.unwrap();
        assert_eq!(
            packages
                .find_one(key.clone())
                .await
                .unwrap()
                .unwrap()
                .get_str("status")
                .unwrap(),
            "failed"
        );
        apps[0].version_number = 2;
        assert!(repo
            .apply_app_index("https://wrong.example", &apps)
            .await
            .is_err());
        repo.apply_app_index(base, &apps).await.unwrap();
        let retry = packages.find_one(key).await.unwrap().unwrap();
        assert_ne!(
            retry.get("rustShellInstaller"),
            queued.get("rustShellInstaller")
        );
        assert_eq!(retry.get_str("status").unwrap(), "download");
        assert_eq!(packages.count_documents(doc! {}).await.unwrap(), 1);
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn refresh_reconciles_missing_default_package_with_current_catalog() {
        let (_dir, _mongo, repo) = fixture().await;
        let base = "https://index.example.test";
        let id = "c".repeat(32);
        let app: AppIndexEntry = serde_json::from_value(serde_json::json!({
            "appId":"8aspz4sfjnp8u89000mh2v1xrdyx97ytn8hq71mdzv4p4d8n0n3h",
            "packageId":id, "versionNumber":2, "name":"Test", "version":"2"
        }))
        .unwrap();
        repo.db
            .collection::<Document>("migrations")
            .insert_many([
                doc! {"_id":"migrations_applied","value":44},
                doc! {"_id":"new_server_migrations_applied","value":false},
            ])
            .await
            .unwrap();
        repo.db
            .collection::<Document>("settings")
            .insert_many([
                doc! {"_id":"appUpdatesEnabled","value":true},
                doc! {"_id":"appIndexUrl","value":base},
            ])
            .await
            .unwrap();
        repo.db.collection::<Document>("appIndex").insert_one(
            doc! {"_id":&app.app_id,"packageId":&id,"versionNumber":2,"hasSentNotifications":true}
        ).await.unwrap();
        repo.initialize_schema(false, false).await.unwrap();
        repo.apply_app_index_entry(base, &app).await.unwrap();
        let packages = repo.db.collection::<Document>("packages");
        let key = doc! {"_id":&id};
        let queued = packages.find_one(key.clone()).await.unwrap().unwrap();
        assert_eq!(queued.get_str("status").unwrap(), "download");
        assert!(!queued.get_bool("isAutoUpdated").unwrap());
        assert_eq!(
            queued.get_str("rustShellExpectedAppId").unwrap(),
            app.app_id
        );
        assert_eq!(
            queued.get_str("url").unwrap(),
            format!("{base}/packages/{id}")
        );
        repo.apply_app_index_entry(base, &app).await.unwrap();
        assert_eq!(
            packages.find_one(key.clone()).await.unwrap().unwrap(),
            queued
        );
        packages
            .update_one(
                key.clone(),
                doc! {"$set":{"appId":&app.app_id,"status":"ready","manifest":{"appVersion":2}}},
            )
            .await
            .unwrap();
        repo.apply_app_index_entry(base, &app).await.unwrap();
        assert!(repo.find("settings", doc! {"_id":"preinstalledApps","value":{"$elemMatch":{"appId":&app.app_id,"packageId":&id,"status":"ready"}}}).await.unwrap().is_some());
        let ready = packages.find_one(key.clone()).await.unwrap();
        repo.apply_app_index_entry(base, &app).await.unwrap();
        assert_eq!(packages.find_one(key).await.unwrap(), ready);
        assert!(repo
            .find(
                "appIndex",
                doc! {"_id":&app.app_id,"hasSentNotifications":true}
            )
            .await
            .unwrap()
            .is_some());
    }
}
