//! Owner and administrator task metadata. The callback capability never leaves the scheduler.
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
    pub grain_id: String,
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
        self.task_page(token, Some(grain), after).await
    }

    pub(crate) async fn admin_scheduled_tasks(
        &self,
        token: &str,
        after: &str,
    ) -> Result<TaskPage, Error> {
        self.task_page(token, None, after).await
    }

    async fn task_page(
        &self,
        token: &str,
        grain: Option<&str>,
        after: &str,
    ) -> Result<TaskPage, Error> {
        if after.len() > 256 {
            return Err(Error::Invalid("Invalid scheduled task cursor."));
        }
        let mut snapshot = self.gateway_snapshot().await?;
        let key = session_key(token)?;
        let (deadline, mut filter) = if let Some(id) = grain {
            let (_, deadline) = self.owner_grain(&mut snapshot, &key, id).await?;
            (deadline, doc! {"grainId":id})
        } else {
            let account = self.snapshot_account(&mut snapshot, &key).await?;
            super::admin_users::require_admin(&account.user)?;
            (account.expires, Document::new())
        };
        if !after.is_empty() {
            filter.insert("_id", doc! {"$gt":after});
        }
        let mut cursor = self.db.collection::<Document>("scheduledJobs")
            .find(filter).sort(doc!{"_id":1})
            .projection(doc!{"grainId":1,"name.defaultText":1,"period":1,"nextPeriodStart":1,"created":1,"rustJobStopped":1})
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
                grain_id: string(&row, "grainId"),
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

#[cfg(test)]
mod tests {
    use crate::{
        repository::{test_rpc, Repository},
        shell_capnp::{grain_handle, FailureCode},
    };
    use mongodb::bson::{doc, DateTime, Document};
    use std::sync::Arc;

    fn grain(account: &test_rpc::Account, id: &str) -> grain_handle::Client {
        let mut request = account.shell.grain_request();
        request.get().set_grain_id(id);
        request.send().pipeline.get_handle()
    }

    async fn check_tasks(handle: &grain_handle::Client, expected: &[&str]) -> capnp::Result<()> {
        let response = handle.list_scheduled_tasks_request().send().promise.await?;
        let page = test_rpc::outcome(response.get()?.get_result()?).unwrap();
        assert!(page.get_next_cursor()?.is_empty());
        let tasks = page.get_tasks()?;
        assert_eq!(tasks.len() as usize, expected.len());
        for (task, name) in tasks.iter().zip(expected) {
            assert_eq!(task.get_description()?.to_str()?, *name);
            assert_eq!(task.get_period()?.to_str()?, "daily");
            assert_eq!(task.get_created()?.to_str()?, "1970-01-01T00:00:00.000Z");
            assert_eq!(task.get_next()?.to_str()?, "1970-01-02T00:00:00.000Z");
            assert!(!task.get_stopped());
        }
        Ok(())
    }

    fn monitor(account: &test_rpc::Account) -> crate::shell_capnp::admin_monitoring::Client {
        account
            .shell
            .account_request()
            .send()
            .pipeline
            .get_account()
            .admin_monitoring_request()
            .send()
            .pipeline
            .get_service()
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn scheduled_task_rpc_tracks_jobs_between_grains() {
        test_rpc::run(check_scope).await;
    }

    async fn check_scope(repo: Arc<Repository>) -> capnp::Result<()> {
        let admin = test_rpc::login(&repo, "Alice").await;
        let bob = test_rpc::login(&repo, "Bob").await;
        let carol = test_rpc::login(&repo, "Carol").await;
        repo.db
            .collection::<Document>("grains")
            .insert_many([
                doc! {"_id":"first","userId":&bob.id},
                doc! {"_id":"second","userId":&carol.id},
            ])
            .await
            .unwrap();
        let jobs = repo.db.collection::<Document>("scheduledJobs");
        jobs.insert_many(["first", "second"].map(|id| {
            doc! {
                "_id":id, "grainId":id, "name":{"defaultText":id},
                "period":"daily", "callback":"private callback",
                "created":DateTime::from_millis(0), "nextPeriodStart":DateTime::from_millis(86_400_000),
            }
        }))
        .await
        .unwrap();

        let monitoring = monitor(&admin);
        let response = monitoring
            .list_scheduled_tasks_request()
            .send()
            .promise
            .await?;
        let page = test_rpc::outcome(response.get()?.get_result()?).unwrap();
        let rows = page.get_tasks()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.get(0).get_grain_id()?.to_str()?, "first");
        assert_eq!(rows.get(1).get_grain_id()?.to_str()?, "second");
        let response = monitor(&bob)
            .list_scheduled_tasks_request()
            .send()
            .promise
            .await?;
        assert_eq!(
            test_rpc::outcome(response.get()?.get_result()?).err(),
            Some(FailureCode::PermissionDenied)
        );

        let first = grain(&bob, "first");
        let second = grain(&carol, "second");
        check_tasks(&first, &["first"]).await?;
        check_tasks(&second, &["second"]).await?;
        // The Rust toolbar is owner-only, including for administrators.
        for (account, foreign) in [(&bob, "second"), (&carol, "first"), (&admin, "first")] {
            let response = grain(account, foreign)
                .list_scheduled_tasks_request()
                .send()
                .promise
                .await?;
            assert_eq!(
                test_rpc::outcome(response.get()?.get_result()?).err(),
                Some(FailureCode::NotFound)
            );
        }

        jobs.update_one(
            doc! {"_id":"first"},
            doc! {"$set":{"grainId":"second","name.defaultText":"moved"}},
        )
        .await
        .unwrap();
        // Even previously acquired handles must return the current job list on refresh.
        check_tasks(&first, &[]).await?;
        check_tasks(&second, &["moved", "second"]).await?;
        let response = monitoring
            .list_scheduled_tasks_request()
            .send()
            .promise
            .await?;
        let page = test_rpc::outcome(response.get()?.get_result()?).unwrap();
        assert_eq!(page.get_tasks()?.get(0).get_grain_id()?.to_str()?, "second");

        // Retaining the service across demotion must not preserve administrator access.
        repo.db
            .collection::<Document>("users")
            .update_one(doc! {"_id":&admin.id}, doc! {"$set":{"isAdmin":false}})
            .await
            .unwrap();
        let response = monitoring
            .list_scheduled_tasks_request()
            .send()
            .promise
            .await?;
        assert_eq!(
            test_rpc::outcome(response.get()?.get_result()?).err(),
            Some(FailureCode::PermissionDenied)
        );
        Ok(())
    }
}
