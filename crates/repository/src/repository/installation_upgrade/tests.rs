use super::*;
use crate::{
    repository::{test_replica::fixture, token_hash},
    shell_capnp::AccountStateChange,
};

async fn installed(repo: &Repository) -> (String, String, String) {
    let token = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    let pkg = "a".repeat(32);
    repo.db
        .collection::<Document>("packages")
        .insert_one(doc! {
            "_id":&pkg,"appId":"app","status":"ready","manifest":{"appVersion":2}
        })
        .await
        .unwrap();
    repo.db
        .collection::<Document>("userActions")
        .insert_one(doc! {
            "userId":&owner,"appId":"app","packageId":&pkg,"appVersion":2
        })
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {
            "_id":"upgrade-grain","userId":&owner,"appId":"app","packageId":"old","appVersion":1
        })
        .await
        .unwrap();
    (token, owner, pkg)
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn upgrade_pages_requeue_only_the_packages_grains_left() {
    let (_dir, _process, repo) = fixture().await;
    let (login, owner, pkg) = installed(&repo).await;
    let packages = repo.db.collection::<Document>("packages");
    let grains = repo.db.collection::<Document>("grains");
    packages
        .insert_many(["old", "alternate", "unused"].map(|id| {
            doc! {"_id":id,"appId":"app","status":"ready","shouldCleanup":id=="old"}
        }))
        .await
        .unwrap();
    // Confirmation previously queued "old", but the remaining grain retained it.
    assert!(repo.claim_package_delete("old").await.unwrap().is_none());
    grains
        .insert_many((0..PAGE_SIZE).map(|i| {
            doc! {"_id":format!("batch-{i:03}"), "userId":&owner,"appId":"app","appVersion":1,
            "packageId":"alternate"}
        }))
        .await
        .unwrap();
    grains.insert_one(doc! {"_id":"foreign","userId":"other","appId":"app","appVersion":1,"packageId":"alternate"}).await.unwrap();
    let views = repo.db.collection::<Document>("sessions");
    views
        .insert_many(
            ["batch-000", "upgrade-grain", "foreign"].map(|id| doc! {"_id":id,"grainId":id}),
        )
        .await
        .unwrap();
    assert_eq!(
        repo.upgrade_installation(&login, &pkg).await.unwrap(),
        PAGE_SIZE as u64 + 1
    );
    assert_eq!(
        grains
            .count_documents(
                doc! {"packageId":&pkg,"rustPendingUpgrade":true,"rustUpgradeGeneration":1}
            )
            .await
            .unwrap(),
        PAGE_SIZE as u64 + 1
    );
    assert_eq!(views.count_documents(doc! {}).await.unwrap(), 1);
    assert!(views
        .find_one(doc! {"_id":"foreign"})
        .await
        .unwrap()
        .is_some());
    assert_eq!(repo.upgrade_installation(&login, &pkg).await.unwrap(), 0);
    assert_eq!(
        packages
            .count_documents(doc! {"shouldCleanup":true})
            .await
            .unwrap(),
        2
    );
    assert!(repo.claim_package_delete("old").await.unwrap().is_some());
    assert!(repo
        .claim_package_delete("alternate")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        packages
            .count_documents(doc! {"shouldCleanup":true})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn bulk_invalidation_revokes_only_matching_pending_results() {
    let (_dir, _process, repo) = fixture().await;
    let (token, owner, pkg) = installed(&repo).await;
    let admin = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let grains = repo.db.collection::<Document>("grains");
    grains
        .insert_one(doc! {"_id":"trash","userId":&owner})
        .await
        .unwrap();
    let views = repo.db.collection::<Document>("sessions");
    let grants = repo.db.collection::<Document>("apiTokens");
    for (id, user) in [
        ("upgrade-grain", "viewer"),
        ("trash", "viewer"),
        ("suspend", &owner),
        ("keep", "viewer"),
    ] {
        views.insert_one(doc! {"_id":id,"grainId":id,"userId":user,
            "powerboxRequest":{"requestingSession":"requester"},"powerboxView":{"fulfill":{"token":id}}}).await.unwrap();
        grants.insert_one(doc! {"_id":token_hash(id),"owner":{"clientPowerboxRequest":{"sessionId":"requester"}}}).await.unwrap();
    }
    repo.upgrade_installation(&token, &pkg).await.unwrap();
    repo.trash_grain(&token, "trash").await.unwrap();
    repo.change_user_state(
        &admin,
        &owner,
        AccountStateChange::Activate,
        AccountStateChange::Suspend,
    )
    .await
    .unwrap();
    for id in ["upgrade-grain", "trash", "suspend", "keep"] {
        assert_eq!(
            views.find_one(doc! {"_id":id}).await.unwrap().is_some(),
            id == "keep",
            "view {id}"
        );
        assert_eq!(
            grants
                .find_one(doc! {"_id":token_hash(id)})
                .await
                .unwrap()
                .is_some(),
            id == "keep",
            "grant {id}"
        );
    }
}

use crate::{backend::Backend, cleanup, sandstorm_capnp::backend_capnp::backend};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
use std::{rc::Rc, time::Duration};
use tokio::{
    net::UnixListener,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct Target(mpsc::UnboundedSender<()>);
impl backend::shutdown_target::Server for Target {
    async fn stop(
        self: Rc<Self>,
        _: backend::shutdown_target::StopParams,
        _: backend::shutdown_target::StopResults,
    ) -> capnp::Result<()> {
        self.0.send(()).unwrap();
        Ok(())
    }
}

struct Stub(mpsc::UnboundedSender<oneshot::Sender<backend::shutdown_target::Client>>);
impl backend::Server for Stub {
    async fn pin_grain_shutdown(
        self: Rc<Self>,
        params: backend::PinGrainShutdownParams,
        mut result: backend::PinGrainShutdownResults,
    ) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_grain_id()?.to_str()?, "upgrade-grain");
        assert_eq!(params.get()?.get_generation(), 1);
        let (send, wait) = oneshot::channel();
        self.0.send(send).ok().unwrap();
        result.get().set_target(wait.await.unwrap());
        Ok(())
    }
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set and backend socket"]
async fn interrupted_upgrade_reconciles_without_stopping_a_replacement() {
    let exercise = async {
        let (dir, _process, repo) = fixture().await;
        let (login, _owner, pkg) = installed(&repo).await;
        repo.upgrade_installation(&login, &pkg).await.unwrap(); // process stops before shutdown
        assert_eq!(repo.upgrade_installation(&login, &pkg).await.unwrap(), 0);
        let mut pending = repo.upgrade_shutdown_page(None).await.unwrap().jobs;
        assert_eq!(pending.len(), 1);
        let job = pending.pop().unwrap();
        let backend = Backend::new(dir.path().join("backend.sock"));
        assert!(cleanup::shutdown_upgraded_grain(&repo, &backend, &job)
            .await
            .is_err());
        assert!(repo.upgrade_pending(&job).await.unwrap());

        let pkg_fields = doc! {"$set":{"manifest.continueCommand":{"argv":["continue"]}}};
        repo.db
            .collection::<Document>("packages")
            .update_one(doc! {"_id":&pkg}, pkg_fields)
            .await
            .unwrap();
        repo.db
            .collection::<Document>("grains")
            .update_one(
                doc! {"_id":"upgrade-grain"},
                doc! {"$set":{"publicId":"example"}},
            )
            .await
            .unwrap();
        assert!(matches!(
            repo.published_grain("example").await,
            Err(Error::Invalid(_))
        ));
        repo.db
            .collection::<Document>("devpackages")
            .insert_one(
                doc! {"_id":"dev","appId":"app","manifest":{"continueCommand":{"argv":["dev"]}}},
            )
            .await
            .unwrap();
        assert!(matches!(
            repo.published_grain("example").await,
            Err(Error::Invalid(_))
        ));

        let listener = UnixListener::bind(dir.path().join("backend.sock")).unwrap();
        let (send, mut pins) = mpsc::unbounded_channel();
        let server = tokio::task::spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, w) = stream.into_split();
                let net = twoparty::VatNetwork::new(
                    r.compat(),
                    w.compat_write(),
                    Side::Server,
                    crate::transport::options(),
                );
                let stub: backend::Client = capnp_rpc::new_client(Stub(send.clone()));
                tokio::task::spawn_local(RpcSystem::new(Box::new(net), Some(stub.client)));
            }
        });
        let duration = Duration::from_secs(10);
        let slow = tokio::task::spawn_local({
            let repo = repo.clone();
            let backend = backend.clone();
            async move { cleanup::shutdown_upgraded_grain(&repo, &backend, &job).await }
        });
        let delayed = timeout(duration, pins.recv()).await.unwrap().unwrap();
        // Start only the normal cleanup worker, as on a fresh shell process.
        let worker =
            tokio::task::spawn_local(cleanup::run(repo.clone(), backend, Default::default()));
        let recovered = timeout(duration, pins.recv()).await.unwrap().unwrap();
        let (stops, mut stopped) = mpsc::unbounded_channel();
        recovered
            .send(capnp_rpc::new_client(Target(stops.clone())))
            .ok()
            .unwrap();
        timeout(duration, stopped.recv()).await.unwrap().unwrap();
        timeout(duration, async {
            while !repo
                .upgrade_shutdown_page(None)
                .await
                .unwrap()
                .jobs
                .is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // Snapshot reads can briefly see the commit preceding the marker removal.
        let launch = timeout(duration, async {
            loop {
                match repo.published_grain("example").await {
                    Ok(launch) => break launch,
                    Err(Error::Invalid("The grain is being upgraded. Try again shortly.")) => {
                        tokio::task::yield_now().await
                    }
                    Err(err) => panic!("unexpected launch error: {err}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(launch.package, "dev");
        assert_eq!(launch.generation, 1);
        assert!(repo.publisher_current("example", &launch).await.unwrap());
        let grains = repo.db.collection::<Document>("grains");
        for change in [
            doc! {"publicId":"replacement"},
            doc! {"trashed":true},
            doc! {"suspended":true},
            doc! {"suspended":"invalid"},
            doc! {"rustPendingUpgrade":true},
            doc! {"rustUpgradeGeneration":2},
        ] {
            grains
                .update_one(doc! {"_id":"upgrade-grain"}, doc! {"$set":&change})
                .await
                .unwrap();
            assert!(!repo.publisher_current("example", &launch).await.unwrap());
            if change.contains_key("suspended") {
                assert!(matches!(
                    repo.published_grain("example").await,
                    Err(Error::GrainUnavailable)
                ));
            }
            grains
                .update_one(doc! {"_id":"upgrade-grain"}, doc! {"$unset":change})
                .await
                .unwrap();
            grains
                .update_one(
                    doc! {"_id":"upgrade-grain"},
                    doc! {"$set":{"publicId":"example","rustUpgradeGeneration":1}},
                )
                .await
                .unwrap();
        }
        // Deliver the delayed lookup after a replacement supervisor can launch.
        delayed
            .send(capnp_rpc::new_client(Target(stops)))
            .ok()
            .unwrap();
        timeout(duration, slow).await.unwrap().unwrap().unwrap();
        assert!(stopped.try_recv().is_err());
        worker.abort();
        server.abort();
    };
    tokio::task::LocalSet::new().run_until(exercise).await;
}
