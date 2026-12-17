//! Administrator-only views over the collections used by the daily usage sampler.
use super::{
    error::storage_error,
    presentation::{at, date, string},
    Error, Repository,
};
use crate::{
    admin_monitor::{AppRow, Counts, Sample, Usage},
    shell_capnp::admin_monitoring::Reporting,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, DateTime, Document};
use std::collections::BTreeMap;

const PERIODS: [&str; 4] = ["daily", "weekly", "monthly", "forever"];

fn number(doc: &Document, key: &str) -> f64 {
    match doc.get(key) {
        Some(Bson::Double(v)) => *v,
        Some(Bson::Int32(v)) => f64::from(*v),
        Some(Bson::Int64(v)) => *v as f64,
        _ => 0.0,
    }
}
fn sample(row: Document) -> Sample {
    Sample {
        id: string(&row, "_id"),
        timestamp: date(row.get("timestamp")),
        periods: PERIODS.map(|p| {
            row.get_document(p)
                .map(|v| Counts {
                    users: number(v, "activeUsers"),
                    grains: number(v, "activeGrains"),
                })
                .unwrap_or_default()
        }),
    }
}
fn app_rows(row: &Document) -> BTreeMap<String, AppRow> {
    let mut rows = BTreeMap::new();
    for (index, period) in PERIODS.iter().enumerate() {
        if let Some(apps) = at(row, &format!("{period}.apps")).and_then(Bson::as_document) {
            for (id, values) in apps {
                if let Some(v) = values.as_document() {
                    let app = rows.entry(id.clone()).or_insert_with(|| AppRow {
                        id: id.clone(),
                        title: id.clone(),
                        periods: Default::default(),
                    });
                    app.periods[index] = [
                        number(v, "owners"),
                        number(v, "sharedUsers"),
                        number(v, "grains"),
                    ];
                }
            }
        }
    }
    rows
}
fn app_title(row: &Document) -> Option<String> {
    let title = string(row, "manifest.appTitle.defaultText");
    if !title.is_empty() {
        return Some(title);
    }
    let action = at(row, "manifest.actions")?
        .as_array()?
        .first()?
        .as_document()?;
    let name = at(action, "title.defaultText")?.as_str()?;
    let name = name.strip_prefix("New ").unwrap_or(name);
    if name.starts_with("Hacker CMS") {
        return Some("Hacker CMS".into());
    }
    name.split_whitespace().next().map(str::to_owned)
}

impl Repository {
    pub(crate) async fn monitor_admin(&self, token: &str) -> Result<(), Error> {
        self.admin_id(token).await.map(|_| ())
    }
    pub(crate) async fn monitor_status(&self, token: &str) -> Result<(Counts, String), Error> {
        self.admin_id(token).await?;
        let sessions = self.db.collection::<Document>("sessions");
        async fn distinct_count(
            sessions: &mongodb::Collection<Document>,
            field: &str,
        ) -> Result<f64, Error> {
            let mut cursor = sessions
                .aggregate([
                    doc! {"$match":{field:{"$type":"string","$ne":""},"denied":{"$exists":false},"rustPowerboxClosing":{"$ne":true},
                    "$or":[{"rustShellSession":{"$ne":true}},{"rustShellLeaseExpires":{"$gt":DateTime::now().timestamp_millis()}}]}},
                    doc! {"$group":{"_id":format!("${field}")}},
                    doc! {"$count":"n"},
                ])
                .await
                .map_err(storage_error("monitor.sessions"))?;
            Ok(cursor
                .try_next()
                .await
                .map_err(storage_error("monitor.sessions"))?
                .map_or(0., |row| number(&row, "n")))
        }
        let (users, grains) = tokio::try_join!(
            distinct_count(&sessions, "userId"),
            distinct_count(&sessions, "grainId")
        )?;
        self.admin_id(token).await?;
        Ok((
            Counts { users, grains },
            format!(
                "{}://{}/",
                self.main_url.scheme(),
                self.wildcard.replace('*', "selftest-monitor")
            ),
        ))
    }
    async fn active_since(&self, since: DateTime) -> Result<Counts, Error> {
        let count = |name, filter| async move {
            self.db
                .collection::<Document>(name)
                .count_documents(filter)
                .await
                .map_err(storage_error("monitor.activity"))
        };
        let (users, grains, deleted) = tokio::try_join!(
            count(
                "users",
                doc! {"expires":{"$exists":false},"loginCredentials":{"$exists":true},"lastActive":{"$gt":since}}
            ),
            count("grains", doc! {"lastUsed":{"$gt":since}}),
            count(
                "deleteStats",
                doc! {"type":"grain","lastActive":{"$gt":since}}
            )
        )?;
        Ok(Counts {
            users: users as f64,
            grains: (grains + deleted) as f64,
        })
    }
    pub(crate) async fn monitor_usage(&self, token: &str) -> Result<Usage, Error> {
        self.admin_id(token).await?;
        let last = self
            .db
            .collection::<Document>("activityStats")
            .find_one(doc! {})
            .sort(doc! {"timestamp":-1})
            .projection(doc! {"timestamp":1})
            .await
            .map_err(storage_error("monitor.latest"))?;
        let since = last
            .and_then(|d| d.get_datetime("timestamp").ok().copied())
            .unwrap_or(DateTime::from_millis(0));
        let (recent, today) = tokio::try_join!(
            self.active_since(DateTime::from_millis(
                DateTime::now().timestamp_millis() - 300_000
            )),
            self.active_since(since)
        )?;
        let setting = self.find("settings", doc! {"_id":"reportStats"}).await?;
        let reporting = match setting.and_then(|v| v.get_bool("value").ok()) {
            Some(true) => Reporting::Enabled,
            Some(false) => Reporting::Disabled,
            None => Reporting::Undecided,
        };
        let stats_token = self
            .find("statsTokens", doc! {})
            .await?
            .map(|d| string(&d, "_id"))
            .unwrap_or_default();
        self.admin_id(token).await?;
        Ok(Usage {
            recent,
            today,
            reporting,
            stats_token,
        })
    }
    pub(crate) async fn monitor_history(
        &self,
        token: &str,
        before: &str,
    ) -> Result<(Vec<Sample>, bool), Error> {
        self.admin_id(token).await?;
        let coll = self.db.collection::<Document>("activityStats");
        let mut filter = doc! {};
        if !before.is_empty() {
            let anchor = coll
                .find_one(doc! {"_id":before})
                .projection(doc! {"timestamp":1})
                .await
                .map_err(storage_error("monitor.history"))?
                .ok_or(Error::NotFound)?;
            let ts = anchor
                .get_datetime("timestamp")
                .map_err(|_| Error::Invalid("Invalid sample date."))?;
            filter = doc! {"$or":[{"timestamp":{"$lt":ts}},{"timestamp":ts,"_id":{"$lt":before}}]};
        }
        let mut projection = doc! {"timestamp":1};
        for p in PERIODS {
            for field in ["activeUsers", "activeGrains"] {
                projection.insert(format!("{p}.{field}"), 1);
            }
        }
        let mut rows: Vec<Document> = coll
            .find(filter)
            .sort(doc! {"timestamp":-1,"_id":-1})
            .projection(projection)
            .limit(31)
            .await
            .map_err(storage_error("monitor.history"))?
            .try_collect()
            .await
            .map_err(storage_error("monitor.history"))?;
        self.admin_id(token).await?;
        let more = rows.len() > 30;
        rows.truncate(30);
        Ok((rows.into_iter().map(sample).collect(), more))
    }
    pub(crate) async fn monitor_apps(&self, token: &str, id: &str) -> Result<Vec<AppRow>, Error> {
        self.admin_id(token).await?;
        let record = self
            .find("activityStats", doc! {"_id":id})
            .await?
            .ok_or(Error::NotFound)?;
        let mut apps = app_rows(&record);
        let ids: Vec<_> = apps.keys().cloned().collect();
        let projection = doc! {"appId":1,"manifest.appTitle.defaultText":1,"manifest.actions.title.defaultText":1};
        let mut packages = self
            .db
            .collection::<Document>("packages")
            .find(doc! {"appId":{"$in":ids},"manifest":{"$exists":true}})
            .sort(doc! {"manifest.appVersion":1})
            .projection(projection)
            .await
            .map_err(storage_error("monitor.packages"))?;
        while let Some(row) = packages
            .try_next()
            .await
            .map_err(storage_error("monitor.packages"))?
        {
            if let Some(app) = apps.get_mut(&string(&row, "appId")) {
                app.title = app_title(&row).unwrap_or_else(|| app.id.clone());
            }
        }
        let mut apps: Vec<_> = apps.into_values().collect();
        apps.sort_by(|a, b| b.periods[0][0].total_cmp(&a.periods[0][0]));
        self.admin_id(token).await?;
        Ok(apps)
    }
    pub(crate) async fn monitor_reporting(&self, token: &str, enabled: bool) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let (tx, _) = write.parts();
        self.db
            .collection::<Document>("settings")
            .update_one(doc! {"_id":"reportStats"}, doc! {"$set":{"value":enabled}})
            .upsert(true)
            .session(&mut *tx)
            .await
            .map_err(storage_error("monitor.reporting"))?;
        self.db
            .collection::<Document>("notifications")
            .delete_many(doc! {"admin.type":"reportStats"})
            .session(tx)
            .await
            .map_err(storage_error("monitor.dismiss"))?;
        write.finish(Ok(())).await
    }
    pub(crate) async fn monitor_rotate(&self, token: &str) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let (tx, _) = write.parts();
        // Serialize rotations by different admins even when the collection starts empty.
        self.db
            .collection::<Document>("rustShellMonitoring")
            .update_one(doc! {"_id":"statsTokenRevision"}, doc! {"$inc":{"value":1}})
            .upsert(true)
            .session(&mut *tx)
            .await
            .map_err(storage_error("monitor.rotate"))?;
        let coll = self.db.collection::<Document>("statsTokens");
        coll.delete_many(doc! {})
            .session(&mut *tx)
            .await
            .map_err(storage_error("monitor.rotate"))?;
        coll.insert_one(doc! {"_id":super::new_sturdy_ref()?})
            .session(tx)
            .await
            .map_err(storage_error("monitor.rotate"))?;
        write.finish(Ok(())).await
    }
    pub(crate) async fn monitor_export(
        &self,
        token: &str,
    ) -> Result<mongodb::Cursor<Document>, Error> {
        self.find("statsTokens", doc! {"_id":token})
            .await?
            .ok_or(Error::NotFound)?;
        self.db
            .collection("activityStats")
            .find(doc! {})
            .sort(doc! {"timestamp":1})
            .await
            .map_err(storage_error("monitor.export"))
    }
}

// These methods run only in the standalone server's sampler, without any browser authority.
impl Repository {
    async fn stats_period(&self, since: DateTime) -> Result<Document, Error> {
        let counts = self.active_since(since).await?;
        let deletions = self
            .aggregate(
                "deleteStats",
                vec![
                    doc! {"$match":{"lastActive":{"$gt":since}}},
                    doc! {"$group":{"_id":{"type":"$type","app":"$appId"},"n":{"$sum":1}}},
                ],
            )
            .await?;
        let mut apps = BTreeMap::<String, Document>::new();
        let mut demos = 0.;
        let mut app_demos = 0.;
        for row in deletions {
            let n = number(&row, "n");
            let kind = string(&row, "_id.type");
            let field = match kind.as_str() {
                "demoUser" => {
                    demos += n;
                    continue;
                }
                "appDemoUser" => {
                    app_demos += n;
                    "appDemoUsers"
                }
                "grain" => "deleted",
                "demoGrain" => "demoed",
                _ => continue,
            };
            let app = string(&row, "_id.app");
            if !app.is_empty() {
                apps.entry(app).or_default().insert(field, n);
            }
        }
        let grain_rows=self.aggregate("grains",vec![
            doc!{"$match":{"lastUsed":{"$gt":since},"appId":{"$type":"string"}}},
            doc!{"$group":{"_id":{"app":"$appId","user":"$userId"},"grains":{"$sum":1}}},
            doc!{"$group":{"_id":"$_id.app","owners":{"$sum":1},"grains":{"$sum":"$grains"}}}
        ]).await?;
        for row in grain_rows {
            let app = apps.entry(string(&row, "_id")).or_default();
            app.insert("owners", number(&row, "owners"));
            app.insert("grains", number(&row, "grains"));
        }
        let shared=self.aggregate("apiTokens",vec![
            doc!{"$match":{"owner.user":{"$exists":true},"lastUsed":{"$gt":since},"grainId":{"$type":"string"}}},
            doc!{"$lookup":{"from":"grains","localField":"grainId","foreignField":"_id","as":"grain"}},
            doc!{"$unwind":"$grain"},doc!{"$match":{"grain.lastUsed":{"$gt":since},"grain.appId":{"$type":"string"}}},
            doc!{"$group":{"_id":{"app":"$grain.appId","user":"$owner.user.accountId"}}},
            doc!{"$group":{"_id":"$_id.app","sharedUsers":{"$sum":1}}}
        ]).await?;
        for row in shared {
            apps.entry(string(&row, "_id"))
                .or_default()
                .insert("sharedUsers", number(&row, "sharedUsers"));
        }
        let apps = apps
            .into_iter()
            .map(|(k, v)| (k, Bson::Document(v)))
            .collect::<Document>();
        Ok(
            doc! {"activeUsers":counts.users,"activeGrains":counts.grains,"demoUsers":demos,"appDemoUsers":app_demos,"apps":apps},
        )
    }

    pub(crate) async fn ensure_stats_token(&self) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("monitor.initialize"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("monitor.initialize"))?;
        // Bootstrap and administrator rotations contend on the same document.
        self.db
            .collection::<Document>("rustShellMonitoring")
            .update_one(doc! {"_id":"statsTokenRevision"}, doc! {"$inc":{"value":1}})
            .upsert(true)
            .session(&mut tx)
            .await
            .map_err(storage_error("monitor.initialize"))?;
        let tokens = self.db.collection::<Document>("statsTokens");
        if tokens
            .find_one(doc! {})
            .session(&mut tx)
            .await
            .map_err(storage_error("monitor.initialize"))?
            .is_none()
        {
            tokens
                .insert_one(doc! {"_id":super::new_sturdy_ref()?})
                .session(&mut tx)
                .await
                .map_err(storage_error("monitor.initialize"))?;
        }
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }

    pub(crate) async fn record_stats(&self, now: DateTime) -> Result<Option<Document>, Error> {
        let start = std::time::Instant::now();
        let mut record = doc! {"timestamp":now};
        const DAY: i64 = 86_400_000;
        for (period, days) in PERIODS.into_iter().zip([1, 7, 30, 0]) {
            let since = if days == 0 {
                0
            } else {
                now.timestamp_millis() - days * DAY
            };
            record.insert(
                period,
                self.stats_period(DateTime::from_millis(since)).await?,
            );
        }
        let rows = self
            .aggregate(
                "users",
                vec![
                    doc! {"$match":{"expires":{"$exists":false},"payments.id":{"$exists":true}}},
                    doc! {"$group":{"_id":"$plan","n":{"$sum":1}}},
                ],
            )
            .await?;
        let mut plans = Document::new();
        for row in rows {
            plans.insert(row.get_str("_id").unwrap_or("undefined"), number(&row, "n"));
        }
        record.insert("plans", plans);
        record.insert("computeTime", start.elapsed().as_millis() as i64);

        // One local record and at most one outgoing report per sampling day, even after restart.
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("monitor.record"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("monitor.record"))?;
        let coll = self.db.collection::<Document>("activityStats");
        let result = coll
            .update_one(
                doc! {"_id":format!("native-{}",now.timestamp_millis()/DAY)},
                doc! {"$setOnInsert":&record},
            )
            .upsert(true)
            .session(&mut tx)
            .await
            .map_err(storage_error("monitor.record"))?;
        if result.upserted_id.is_none() {
            tx.abort_transaction()
                .await
                .map_err(storage_error("monitor.record"))?;
            return Ok(None);
        }
        let age = coll
            .count_documents(doc! {})
            .session(&mut tx)
            .await
            .map_err(storage_error("monitor.record"))?;
        let settings = self.db.collection::<Document>("settings");
        let report = settings
            .find_one(doc! {"_id":"reportStats"})
            .session(&mut tx)
            .await
            .map_err(storage_error("monitor.record"))?;
        if age > 3 && report.is_none() {
            settings
                .insert_one(doc! {"_id":"reportStats","value":"unset"})
                .session(&mut tx)
                .await
                .map_err(storage_error("monitor.prompt"))?;
            let mut users = self
                .db
                .collection::<Document>("users")
                .find(doc! {"isAdmin":true})
                .projection(doc! {"_id":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("monitor.prompt"))?;
            while let Some(user) = users
                .next(&mut tx)
                .await
                .transpose()
                .map_err(storage_error("monitor.prompt"))?
            {
                let notification = doc! {"_id":super::new_sturdy_ref()?,"userId":string(&user,"_id"),"timestamp":now,"isUnread":true,"admin":{"action":"/admin/stats","type":"reportStats"}};
                self.db
                    .collection::<Document>("notifications")
                    .insert_one(notification)
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("monitor.prompt"))?;
            }
        }
        super::writes::commit_once_more_if_unknown(&mut tx).await?;
        record.insert("serverAge", age as i64);
        Ok(
            (age > 3 && report.and_then(|v| v.get_bool("value").ok()) == Some(true))
                .then_some(record),
        )
    }

    pub(crate) async fn reporting_enabled(&self) -> Result<bool, Error> {
        Ok(self
            .find("settings", doc! {"_id":"reportStats"})
            .await?
            .and_then(|v| v.get_bool("value").ok())
            == Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_samples_and_apps_only_present_in_longer_windows() {
        let row = doc! {"_id":"sample","timestamp":DateTime::from_millis(0),"weekly":{"activeUsers":3i64,"apps":{"old":{"owners":2.,"sharedUsers":1}}}};
        let apps = app_rows(&row);
        assert_eq!(apps["old"].periods[1], [2., 1., 0.]);
        assert_eq!(apps["old"].periods[0], [0.; 3]);
        let record = sample(row);
        assert_eq!(record.periods[1].users, 3.);
        assert_eq!(record.timestamp, "1970-01-01T00:00:00.000Z");
    }
}

#[cfg(test)]
mod sampling_test;
