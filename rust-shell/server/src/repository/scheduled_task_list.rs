//! Owner-visible task metadata. The callback capability never leaves the scheduler.
use super::{
    denied,
    grain_management::validate_id,
    presentation::{at, clipped, date, string},
    sessions::session_key,
    storage_error, Error, Repository,
};
use mongodb::bson::{doc, DateTime, Document};

const PAGE_SIZE: usize = 25;

pub(crate) struct Task {
    pub description: String,
    pub period: String,
    pub next: String,
    pub created: String,
    pub stopped: bool,
}
pub(crate) struct TaskPage {
    pub tasks: Vec<Task>,
    pub next_cursor: String,
}

impl Repository {
    pub(crate) async fn scheduled_tasks(
        &self,
        token: &str,
        grain: &str,
        after: &str,
    ) -> Result<TaskPage, Error> {
        validate_id(grain)?;
        if after.len() > 256 {
            return Err(Error::Invalid("Invalid scheduled task cursor."));
        }
        let mut snapshot = self.gateway_snapshot().await?;
        let (_, deadline) = self
            .owner_grain(&mut snapshot, &session_key(token)?, grain)
            .await?;
        let mut filter = doc! {"grainId":grain};
        if !after.is_empty() {
            filter.insert("_id", doc! {"$gt":after});
        }
        let mut cursor = self.db.collection::<Document>("scheduledJobs")
            .find(filter).sort(doc!{"_id":1})
            .projection(doc!{"name.defaultText":1,"period":1,"nextPeriodStart":1,"created":1,"rustJobStopped":1})
            .limit((PAGE_SIZE+1) as i64).session(&mut snapshot).await
            .map_err(storage_error("scheduled_tasks.list"))?;
        let mut tasks = Vec::new();
        let mut last = String::new();
        let mut next_cursor = String::new();
        while let Some(row) = cursor.next(&mut snapshot).await {
            let row = row.map_err(storage_error("scheduled_tasks.page"))?;
            if tasks.len() == PAGE_SIZE {
                next_cursor = last;
                break;
            }
            last = row
                .get_str("_id")
                .map_err(|_| Error::Unavailable)?
                .to_owned();
            tasks.push(Task {
                description: clipped(&string(&row, "name.defaultText"), 512, "Untitled task"),
                period: clipped(&string(&row, "period"), 32, "One-time"),
                next: date(at(&row, "nextPeriodStart")),
                created: date(at(&row, "created")),
                stopped: row.get_bool("rustJobStopped").unwrap_or(false),
            });
        }
        if deadline <= DateTime::now().timestamp_millis() {
            return Err(denied());
        }
        Ok(TaskPage { tasks, next_cursor })
    }
}
