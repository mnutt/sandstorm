//! Durable scheduling and safe publication of optional author metadata.
use super::{
    app_updates::{finish, number},
    error::storage_error,
    presentation::string,
    unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    options::ReadConcern,
    ClientSession,
};

#[derive(Clone)]
pub struct MaintenanceJob {
    pub id: String,
    pub revision: i64,
    pub url: String,
}
pub fn valid_fingerprint(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}
impl Repository {
    pub(super) async fn queue_keybase(
        &self,
        tx: &mut ClientSession,
        fingerprint: &str,
    ) -> Result<(), Error> {
        if fingerprint.is_empty() {
            return Ok(());
        }
        if !valid_fingerprint(fingerprint) {
            return Err(Error::Invalid("Invalid author fingerprint."));
        }
        self.db
            .collection::<Document>("rustShellMaintenance")
            .update_one(
                doc! {"_id":format!("keybase:{fingerprint}")},
                doc! {"$inc":{"revision":1},"$set":{"nextRun":DateTime::from_millis(0)}},
            )
            .upsert(true)
            .session(tx)
            .await
            .map_err(storage_error("keybase.queue"))?;
        Ok(())
    }
    pub async fn maintenance_plan(
        &self,
        active_lookups: &[String],
    ) -> Result<(Vec<MaintenanceJob>, Option<i64>), Error> {
        let queue = self.db.collection::<Document>("rustShellMaintenance");
        let index = queue
            .find_one_and_update(
                doc! {"_id":"appIndex"},
                doc! {"$setOnInsert":{"revision":0,"nextRun":DateTime::from_millis(0)}},
            )
            .upsert(true)
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .map_err(storage_error("maintenance.initialize"))?;
        let enabled = self
            .find("settings", doc! {"_id":"appUpdatesEnabled","value":true})
            .await?
            .is_some();
        let url = self
            .find("settings", doc! {"_id":"appIndexUrl"})
            .await?
            .map(|row| string(&row, "value"))
            .unwrap_or_default();
        // Keep the index on its own schedule, independent of an author lookup backlog.
        let slots = 4usize.saturating_sub(active_lookups.len());
        let mut rows = if slots > 0 {
            self.aggregate("rustShellMaintenance", vec![
                doc! {"$match":{"_id":{"$regex":"^keybase:[0-9A-F]{40}$","$nin":active_lookups},"nextRun":{"$type":"date"}}},
                doc! {"$sort":{"nextRun":1,"_id":1}}, doc! {"$limit":slots as i64},
                doc! {"$project":{"revision":1,"nextRun":1}}
            ]).await?
        } else {
            Vec::new()
        };
        rows.extend(index);
        let now = DateTime::now().timestamp_millis();
        let mut jobs = Vec::new();
        let mut next = None;
        for row in rows {
            let id = string(&row, "_id");
            let job_url = if id == "appIndex" {
                if !enabled || url.is_empty() {
                    continue;
                }
                url.clone()
            } else if let Some(fingerprint) = id
                .strip_prefix("keybase:")
                .filter(|fp| valid_fingerprint(fp))
            {
                format!("https://keybase.io/_/api/1.0/user/lookup.json?key_fingerprint={fingerprint}&fields=basics,profile,proofs_summary")
            } else {
                continue;
            };
            let mut at = row
                .get_datetime("nextRun")
                .map_err(|_| unavailable())?
                .timestamp_millis();
            if id == "appIndex" && string(&row, "source") != url {
                at = 0;
            }
            if at <= now {
                jobs.push(MaintenanceJob {
                    id,
                    revision: number(row.get("revision")).unwrap_or(0),
                    url: job_url,
                });
            } else {
                next = Some(next.map_or(at, |old: i64| old.min(at)));
            }
        }
        Ok((jobs, next))
    }
    pub async fn finish_index_refresh(&self, job: &MaintenanceJob) -> Result<(), Error> {
        let day = 24 * 60 * 60 * 1000;
        let next = (DateTime::now().timestamp_millis() / day + 1) * day;
        self.db.collection::<Document>("rustShellMaintenance").update_one(doc! {"_id":&job.id,"revision":job.revision},doc! {"$set":{"nextRun":DateTime::from_millis(next),"source":&job.url,"lastSuccess":DateTime::now()},"$unset":{"error":""}}).await.map_err(storage_error("app_index.finish"))?;
        Ok(())
    }
    pub async fn maintenance_failed(
        &self,
        job: &MaintenanceJob,
        message: &str,
    ) -> Result<(), Error> {
        self.db.collection::<Document>("rustShellMaintenance").update_one(doc! {"_id":&job.id,"revision":job.revision},doc! {"$set":{"nextRun":DateTime::from_millis(DateTime::now().timestamp_millis()+60000),"source":&job.url,"error":message}}).await.map_err(storage_error("maintenance.failed"))?;
        Ok(())
    }
    pub async fn publish_keybase(
        &self,
        job: &MaintenanceJob,
        value: &serde_json::Value,
    ) -> Result<(), Error> {
        let fingerprint = job
            .id
            .strip_prefix("keybase:")
            .filter(|fp| valid_fingerprint(fp))
            .ok_or(Error::Invalid("Invalid author fingerprint."))?;
        let people = value
            .get("them")
            .and_then(serde_json::Value::as_array)
            .ok_or(Error::Invalid("Invalid Keybase response."))?;
        if value
            .pointer("/status/code")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|code| code != 0)
        {
            return Err(Error::Invalid("Keybase lookup failed."));
        }
        let mut profile = Document::new();
        if let Some(person) = people.first() {
            for (key, path) in [
                ("displayName", "/profile/full_name"),
                ("handle", "/basics/username"),
            ] {
                if let Some(text) = person.pointer(path).and_then(serde_json::Value::as_str) {
                    profile.insert(key, text);
                }
            }
            let mut proofs = Vec::new();
            if let Some(rows) = person
                .pointer("/proofs_summary/all")
                .and_then(serde_json::Value::as_array)
            {
                for row in rows {
                    if let Some(fields) = row.as_object() {
                        let mut proof = Document::new();
                        for (key, value) in fields {
                            if key.contains(['.', '$'])
                                || value.is_object()
                                || value.is_array()
                                || value.is_null()
                            {
                                continue;
                            }
                            let value = mongodb::bson::serialize_to_bson(value)
                                .map_err(|_| unavailable())?;
                            proof.insert(key, value);
                        }
                        proof.insert("status", "unverified");
                        proofs.push(Bson::Document(proof));
                    }
                }
            }
            profile.insert("proofs", proofs);
        }
        profile.insert("_id", fingerprint);
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("keybase.publish"))?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(storage_error("keybase.publish"))?;
        let outcome=async {
            if self.db.collection::<Document>("rustShellMaintenance").update_one(doc! {"_id":&job.id,"revision":job.revision},doc! {"$unset":{"nextRun":"","error":""},"$set":{"lastSuccess":DateTime::now()}}).session(&mut tx).await.map_err(storage_error("keybase.publish"))?.matched_count==0 {return Ok(())}
            self.db.collection::<Document>("keybaseProfiles").replace_one(doc! {"_id":fingerprint},profile).upsert(true).session(&mut tx).await.map_err(storage_error("keybase.publish"))?;
            Ok(())
        }.await;
        finish(&mut tx, outcome).await
    }
}
