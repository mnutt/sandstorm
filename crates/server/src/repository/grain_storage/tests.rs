use super::*;
use crate::{
    backend::Backend, cleanup, repository::test_replica::fixture,
    sandstorm_capnp::backend_capnp::backend, storage_usage::recount,
};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[derive(Default)]
struct Disk {
    whole: Cell<Option<u64>>,
    offline: Cell<bool>,
    measured: RefCell<Vec<String>>,
}

impl backend::Server for Disk {
    async fn get_user_storage_usage(
        self: Rc<Self>,
        _: backend::GetUserStorageUsageParams,
        mut results: backend::GetUserStorageUsageResults,
    ) -> capnp::Result<()> {
        if self.offline.get() {
            return Err(capnp::Error::disconnected("offline".into()));
        }
        results.get().set_size(
            self.whole
                .get()
                .ok_or_else(|| capnp::Error::unimplemented("local backend".into()))?,
        );
        Ok(())
    }
    async fn get_grain_storage_usage(
        self: Rc<Self>,
        p: backend::GetGrainStorageUsageParams,
        mut r: backend::GetGrainStorageUsageResults,
    ) -> capnp::Result<()> {
        let id = p.get()?.get_grain_id()?.to_str()?;
        self.measured.borrow_mut().push(id.to_owned());
        r.get().set_size(match id {
            "idle" => 60,
            "already-gone" => 0,
            _ => panic!("unexpected measurement of {id}"),
        });
        Ok(())
    }
    async fn delete_grain(
        self: Rc<Self>,
        _: backend::DeleteGrainParams,
        _: backend::DeleteGrainResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

async fn serve(dir: &Path) -> (Rc<Disk>, Backend) {
    let disk = Rc::new(Disk::default());
    let client: backend::Client = capnp_rpc::new_client_from_rc(disk.clone());
    let socket = dir.join("backend");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::task::spawn_local(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, write) = stream.into_split();
            let network = twoparty::VatNetwork::new(
                read.compat(),
                write.compat_write(),
                Side::Server,
                crate::transport::options(),
            );
            tokio::task::spawn_local(RpcSystem::new(
                Box::new(network),
                Some(client.client.clone()),
            ));
        }
    });
    (disk, Backend::new(socket))
}

async fn owner(repo: &Repository) -> (String, String) {
    let token = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    (owner, token)
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn migrated_grains_reconcile_from_remaining_files_after_delete() {
    tokio::task::LocalSet::new().run_until(async {
        let (dir,_mongo,repo)=fixture().await;
        let (disk,backend)=serve(dir.path()).await;
        let (owner,token)=owner(&repo).await;
        let users=repo.db.collection::<Document>("users");
        let grains=repo.db.collection::<Document>("grains");
        // Positive legacy totals could include an unsized grain (whole-account
        // measurement), or omit it entirely (Meteor's sum of known grain sizes).
        for (initial,report_before_delete) in [(200,false),(100,false),(100,true)] {
            users.update_one(doc!{"_id":&owner},doc!{"$set":{"storageUsage":initial},"$unset":{"rustShellWholeStorage":""}}).await.unwrap();
            grains.insert_many([
                doc!{"_id":"remove","userId":&owner,"trashed":true},
                doc!{"_id":"idle","userId":&owner},
                doc!{"_id":"already-gone","userId":&owner},
                doc!{"_id":"accounted","userId":&owner,"size":40},
            ]).await.unwrap();
            if report_before_delete {repo.report_grain_size("remove",100).await.unwrap();}
            let stale=repo.begin_storage_refresh(&owner).await.unwrap().unwrap();
            let job=repo.remove_grain(&token,"remove").await.unwrap().unwrap();
            assert!(repo.begin_storage_refresh(&owner).await.unwrap().is_none());
            cleanup::delete_grain(&repo,&backend,&job).await.unwrap();
            disk.offline.set(true);
            assert!(recount(&repo,&backend,&owner).await.is_err());
            assert!(repo.storage_recount_page(None, false).await.unwrap().jobs.contains(&owner));
            disk.offline.set(false);
            recount(&repo,&backend,&owner).await.unwrap();
            assert!(!repo.finish_storage_refresh(stale,Some(200)).await.unwrap());
            assert!(users.find_one(doc!{"_id":&owner,"storageUsage":100,"rustShellWholeStorage":false}).await.unwrap().is_some());
            assert!(repo.storage_recount_page(None, false).await.unwrap().jobs.is_empty());
            let mut measured=disk.measured.take(); measured.sort();
            assert_eq!(measured,["already-gone","idle"]);
            grains.delete_many(doc!{"userId":&owner}).await.unwrap();
        }
    }).await;
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn quota_disabled_account_recounts_and_enforces_unchanged_grains_when_enabled() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (dir, _mongo, repo) = fixture().await;
            let (_disk, backend) = serve(dir.path()).await;
            let (owner, token) = owner(&repo).await;
            let users = repo.db.collection::<Document>("users");
            let grains = repo.db.collection::<Document>("grains");
            grains
                .insert_many(
                    ["remove", "keep"]
                        .map(|id| doc! {"_id":id,"userId":&owner,"trashed":true,"size":0}),
                )
                .await
                .unwrap();
            for id in ["remove", "keep"] {
                repo.report_grain_size(id, 50).await.unwrap();
            }
            let job = repo.remove_grain(&token, "remove").await.unwrap().unwrap();
            cleanup::delete_grain(&repo, &backend, &job).await.unwrap();
            assert!(users
                .find_one(doc! {"_id":&owner,"storageUsage":{"$exists":false}})
                .await
                .unwrap()
                .is_some());
            users
                .update_one(
                    doc! {"_id":&owner},
                    doc! {"$set":{"isAdmin":false,"cachedStorageQuota":25}},
                )
                .await
                .unwrap();
            repo.db
                .collection::<Document>("settings")
                .insert_many(
                    ["quotaEnabled", "quotaLdapEnabled"].map(|id| doc! {"_id":id,"value":true}),
                )
                .await
                .unwrap();
            let mut tx = repo.db.client().start_session().await.unwrap();
            tx.start_transaction().await.unwrap();
            assert!(matches!(
                repo.check_start_quota(&mut tx, &owner).await,
                Err(Error::Invalid(_))
            ));
            tx.abort_transaction().await.unwrap();
            recount(&repo, &backend, &owner).await.unwrap();
            assert!(users
                .find_one(doc! {"_id":&owner,"storageUsage":50})
                .await
                .unwrap()
                .is_some());
            repo.db
                .collection::<Document>("settings")
                .delete_many(doc! {})
                .await
                .unwrap();
            repo.report_grain_size("keep", 55).await.unwrap();
            assert!(users
                .find_one(doc! {"_id":owner,"storageUsage":55})
                .await
                .unwrap()
                .is_some());
        })
        .await;
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn authoritative_total_is_replaced_after_physical_cleanup_and_never_incremented() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (dir, _mongo, repo) = fixture().await;
            let (disk, backend) = serve(dir.path()).await;
            let (owner, token) = owner(&repo).await;
            let users = repo.db.collection::<Document>("users");
            repo.db
                .collection::<Document>("grains")
                .insert_one(doc! {"_id":"grain","userId":&owner,"size":40,"trashed":true})
                .await
                .unwrap();
            disk.whole.set(Some(60));
            recount(&repo, &backend, &owner).await.unwrap(); // Includes as-yet unreported growth.
            let stale = repo.begin_storage_refresh(&owner).await.unwrap().unwrap();
            repo.report_grain_size("grain", 60).await.unwrap();
            assert!(users
                .find_one(doc! {"_id":&owner,"storageUsage":60,"rustShellStoragePending":true})
                .await
                .unwrap()
                .is_some());
            assert!(!repo.finish_storage_refresh(stale, Some(80)).await.unwrap());
            let backups = repo.db.collection::<Document>("rustShellBackups");
            backups
                .insert_one(doc! {"_id":"restore","accountId":&owner,"restoreGrainId":"pending"})
                .await
                .unwrap();
            assert!(repo.begin_storage_refresh(&owner).await.unwrap().is_none());
            backups.delete_one(doc! {"_id":"restore"}).await.unwrap();
            let job = repo.remove_grain(&token, "grain").await.unwrap().unwrap();
            cleanup::delete_grain(&repo, &backend, &job).await.unwrap();
            disk.whole.set(Some(9));
            recount(&repo, &backend, &owner).await.unwrap();
            assert!(users
                .find_one(doc! {"_id":owner,"storageUsage":9})
                .await
                .unwrap()
                .is_some());
            assert!(disk.measured.borrow().is_empty());
        })
        .await;
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn setting_storage_pending_wakes_file_cleanup() {
    let (_dir, _mongo, repo) = fixture().await;
    let mut changes = repo.subscribe_file_changes();
    changes.wait_for(|ready| *ready).await.unwrap();
    repo.db
        .collection::<Document>("users")
        .insert_one(doc! {"_id":"storage-owner"})
        .await
        .unwrap();
    changes.borrow_and_update();
    repo.db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":"storage-owner"},
            doc! {"$set":{"rustShellStoragePending":true}},
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn quota_check_repairs_a_cold_account_even_when_admission_aborts() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (dir, _mongo, repo) = fixture().await;
            let (disk, backend) = serve(dir.path()).await;
            let (owner, _) = owner(&repo).await;
            let users = repo.db.collection::<Document>("users");
            users
                .update_one(
                    doc! {"_id":&owner},
                    doc! {"$set":{"isAdmin":false,"cachedStorageQuota":50}},
                )
                .await
                .unwrap();
            repo.db
                .collection::<Document>("settings")
                .insert_many(
                    ["quotaEnabled", "quotaLdapEnabled"].map(|id| doc! {"_id":id,"value":true}),
                )
                .await
                .unwrap();
            repo.db
                .collection::<Document>("grains")
                .insert_one(doc! {"_id":"legacy","userId":&owner,"size":100})
                .await
                .unwrap();
            for prior in [
                doc! {"storageUsage":10},
                doc! {"storageUsage":40,"rustShellWholeStorage":false},
                doc! {"storageUsage":200},
            ] {
                users
                    .update_one(
                        doc! {"_id":&owner},
                        doc! {"$unset":{"rustShellStorageEpoch":"","rustShellWholeStorage":""}},
                    )
                    .await
                    .unwrap();
                users
                    .update_one(doc! {"_id":&owner}, doc! {"$set":prior.clone()})
                    .await
                    .unwrap();
                let whole = prior.get_i32("storageUsage").unwrap() == 200;
                // The last account's stored whole measurement may include storage not
                // attributable to the grain. Its cached balance still controls admission.
                let quota = if whole { 125 } else { 50 };
                users
                    .update_one(
                        doc! {"_id":&owner},
                        doc! {"$set":{"cachedStorageQuota":quota}},
                    )
                    .await
                    .unwrap();
                disk.whole.set(if whole { Some(160) } else { None });
                let mut tx = repo.db.client().start_session().await.unwrap();
                tx.start_transaction().await.unwrap();
                assert!(matches!(
                    repo.check_start_quota(&mut tx, &owner).await,
                    Err(Error::Invalid(_))
                ));
                tx.abort_transaction().await.unwrap();
                assert!(repo
                    .storage_recount_page(None, true)
                    .await
                    .unwrap()
                    .jobs
                    .contains(&owner));
                recount(&repo, &backend, &owner).await.unwrap();
                let expected = if whole { 160 } else { 100 };
                assert!(users
                    .find_one(
                        doc! {"_id":&owner,"storageUsage":expected,"rustShellWholeStorage":whole}
                    )
                    .await
                    .unwrap()
                    .is_some());
                assert!(repo
                    .storage_recount_page(None, true)
                    .await
                    .unwrap()
                    .jobs
                    .is_empty());
            }
        })
        .await;
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn older_workers_can_maintain_a_new_workers_verified_total() {
    let (_dir, _mongo, repo) = fixture().await;
    let (owner, _) = owner(&repo).await;
    let next_epoch = repo.begin_storage_epoch().await.unwrap();
    assert!(next_epoch > repo.storage_epoch);
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":"measured-grain","userId":&owner,"size":25_i64})
        .await
        .unwrap();
    let refresh = repo.begin_storage_refresh(&owner).await.unwrap().unwrap();
    assert!(repo.finish_storage_refresh(refresh, None).await.unwrap());
    repo.report_grain_size("measured-grain", 30).await.unwrap();
    let user = repo
        .find("users", doc! {"_id":owner})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.get_i64("rustShellStorageEpoch").unwrap(), next_epoch);
    assert_eq!(user.get_i64("storageUsage").unwrap(), 30);
    assert!(!user.contains_key("rustShellStoragePending"));
}
