use super::*;
use crate::sandstorm_capnp::{grain_capnp::scheduled_job::callback, supervisor_capnp::supervisor};
use std::{cell::Cell, rc::Rc};
use tokio::sync::Notify;

struct Callback {
    calls: Rc<Cell<usize>>,
    heartbeat: Rc<Notify>,
}

impl callback::Server for Callback {
    async fn run(
        self: Rc<Self>,
        _: callback::RunParams,
        mut result: callback::RunResults,
    ) -> capnp::Result<()> {
        self.calls.set(self.calls.get() + 1);
        self.heartbeat.notified().await;
        result.get().set_cancel_future_runs(true);
        Ok(())
    }
}
struct Supervisor(Rc<Notify>);
impl supervisor::Server for Supervisor {
    async fn keep_alive(
        self: Rc<Self>,
        _: supervisor::KeepAliveParams,
        _: supervisor::KeepAliveResults,
    ) -> capnp::Result<()> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn expired_or_reclaimed_lease_cannot_dispatch() {
    let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
    let jobs = repo.db.collection::<Document>("scheduledJobs");
    let due = DateTime::from_millis(0);
    jobs.insert_one(doc! {"_id":"job","callback":"test","rustClaimableAt":due})
        .await
        .unwrap();
    let old = repo.claim_due_job(&[]).await.unwrap().unwrap();
    let calls = Rc::new(Cell::new(0));
    let heartbeat = Rc::new(Notify::new());
    let callback: callback::Client = capnp_rpc::new_client(Callback {
        calls: calls.clone(),
        heartbeat: heartbeat.clone(),
    });
    let supervisor: supervisor::Client = capnp_rpc::new_client(Supervisor(heartbeat));
    let dispatch = |run| {
        crate::scheduler::dispatch(
            &repo,
            run,
            callback.clone(),
            supervisor.clone(),
            Duration::from_millis(1),
        )
    };
    jobs.update_one(doc! {"_id":"job"}, doc! {"$set":{"rustClaimableAt":due}})
        .await
        .unwrap();
    assert!(!repo.renew_job(&old).await.unwrap());
    assert!(dispatch(&old).await.is_err());
    repo.finish_job(&old, JobOutcome::Ran { cancel: true })
        .await
        .unwrap();
    let current = repo.claim_due_job(&[]).await.unwrap().unwrap();
    assert!(dispatch(&old).await.is_err());
    assert_eq!(calls.get(), 0);
    assert!(
        tokio::time::timeout(Duration::from_secs(3), dispatch(&current))
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(calls.get(), 1);
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn scheduled_backlog_claims_only_available_slots() {
    let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
    let jobs = repo.db.collection::<Document>("scheduledJobs");
    let capacity = crate::scheduler::MAX_CONCURRENT_JOBS;
    let grain_limit = crate::scheduler::MAX_JOBS_PER_GRAIN;
    // All five jobs for the busy grain are older than every competing job.
    jobs.insert_many((0..capacity + 2).map(|i| {
        let grain = if i <= grain_limit {
            "busy".to_owned()
        } else {
            format!("other-{i}")
        };
        doc! {"_id":i as i32,"grainId":grain,"rustClaimableAt":DateTime::from_millis(i as i64)}
    }))
    .await
    .unwrap();
    let plan = repo
        .db
        .run_command(doc! {"explain":{"find":"scheduledJobs","filter":due_jobs(),
        "sort":{"rustClaimableAt":1},"hint":DUE_INDEX,"limit":1},"verbosity":"executionStats"})
        .await
        .unwrap();
    let stats = plan.get_document("executionStats").unwrap();
    assert_eq!(stats.get_i32("totalKeysExamined").unwrap(), 1);
    assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 1);
    tokio::task::LocalSet::new()
        .run_until(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let queue = repo.clone();
            let worker = tokio::task::spawn_local(async move {
                crate::scheduler::run_queue(&queue, move |job| {
                    let (release, wait) = tokio::sync::oneshot::channel::<()>();
                    tx.send((job.grain().unwrap().to_owned(), release)).unwrap();
                    async move {
                        let _ = wait.await;
                    }
                })
                .await;
            });
            let mut active = Vec::new();
            for _ in 0..capacity {
                active.push(
                    tokio::time::timeout(Duration::from_secs(5), rx.recv())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            assert_eq!(
                jobs.count_documents(doc! {"rustJobLease":{"$exists":true}})
                    .await
                    .unwrap(),
                capacity as u64
            );
            assert_eq!(
                active.iter().filter(|(grain, _)| grain == "busy").count(),
                grain_limit
            );
            assert_eq!(
                jobs.count_documents(doc! {"grainId":"busy","rustJobLease":{"$exists":false}})
                    .await
                    .unwrap(),
                1
            );
            let slot = active
                .iter()
                .position(|(grain, _)| grain == "busy")
                .unwrap();
            active.swap_remove(slot).1.send(()).unwrap();
            let (grain, _last) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(grain, "busy");
            worker.abort();
        })
        .await;
}
