use super::*;
use crate::oauth::{Provider, Service};
use crate::sandstorm_capnp::backend_capnp::backend;
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
use std::{rc::Rc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct CheckedBackup {
    id: String,
    start_admission: oneshot::Sender<()>,
    admitted: oneshot::Receiver<bool>,
}

struct DelayedBackend(mpsc::UnboundedSender<CheckedBackup>);

impl backend::Server for DelayedBackend {
    async fn backup_grain_checked(
        self: Rc<Self>,
        params: backend::BackupGrainCheckedParams,
        _: backend::BackupGrainCheckedResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let (start_admission, wait) = oneshot::channel();
        let (completed, admitted) = oneshot::channel();
        self.0
            .send(CheckedBackup {
                id: p.get_backup_id()?.to_str()?.into(),
                start_admission,
                admitted,
            })
            .ok()
            .unwrap();
        wait.await.unwrap();
        let result = p.get_admission()?.admit_request().send().promise.await;
        completed.send(result.is_ok()).unwrap();
        result.map(|_| ())
    }
}

#[tokio::test]
#[ignore = "owns a temporary Mongo replica set"]
async fn backup_creation_fences_expiry_upgrade_and_caller_disconnect() {
    tokio::task::LocalSet::new().run_until(exercise()).await;
}

async fn exercise() {
    let (dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let login = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    let grains = repo.db.collection::<Document>("grains");
    let backups = repo.db.collection::<Document>("rustShellBackups");
    grains
        .insert_one(
            doc! {"_id":"grain","userId":owner,"appId":"app","appVersion":1,"packageId":"original"},
        )
        .await
        .unwrap();

    let plan = repo.prepare_backup(&login, "grain").await.unwrap();
    repo.admit_backup(&login, &plan).await.unwrap();
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$set":{"packageId":"replacement"}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.ready_backup(&login, &plan).await,
        Err(Error::BackupUnavailable)
    );
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$set":{"packageId":"original","rustUpgradeGeneration":2}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.admit_backup(&login, &plan).await,
        Err(Error::BackupUnavailable)
    );
    assert_eq!(
        repo.ready_backup(&login, &plan).await,
        Err(Error::BackupUnavailable)
    );
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$set":{"rustPendingUpgrade":true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.prepare_backup(&login, "grain").await,
        Err(Error::BackupUnavailable)
    ));
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$unset":{"rustPendingUpgrade":""}},
        )
        .await
        .unwrap();

    let mounts = repo.db.collection::<Document>("devpackages");
    mounts
        .insert_one(
            doc! {"_id":"dev","appId":"app","rustViewRevision":1,"manifest":{"appVersion":3}},
        )
        .await
        .unwrap();
    let mounted = repo.prepare_backup(&login, "grain").await.unwrap();
    assert_eq!(mounted.info.app_version, 3);
    mounts
        .update_one(doc! {"_id":"dev"}, doc! {"$inc":{"rustViewRevision":1}})
        .await
        .unwrap();
    assert_eq!(
        repo.ready_backup(&login, &mounted).await,
        Err(Error::BackupUnavailable)
    );

    let path = dir.path().join("backup.sock");
    let socket = tokio::net::UnixListener::bind(&path).unwrap();
    let (calls, mut pending) = mpsc::unbounded_channel();
    let service: backend::Client = capnp_rpc::new_client(DelayedBackend(calls));
    let server = tokio::task::spawn_local(async move {
        while let Ok((peer, _)) = socket.accept().await {
            let (read, write) = peer.into_split();
            let network = twoparty::VatNetwork::new(
                read.compat(),
                write.compat_write(),
                Side::Server,
                crate::transport::options(),
            );
            tokio::task::spawn_local(RpcSystem::new(
                Box::new(network),
                Some(service.client.clone()),
            ));
        }
    });
    let origin = "https://example.org";
    let session = crate::session::Session {
        github: Service::new(origin, Provider::Github),
        google: Service::new(origin, Provider::Google),
        oidc: Service::new(origin, Provider::Oidc),
        origin: origin.into(),
        bridge: None,
        token: login,
        repository: Some(repo.clone()),
        backend: Some(crate::backend::Backend::new(path)),
        file_jobs: Default::default(),
    };
    let start = || {
        let session = session.clone();
        tokio::task::spawn_local(async move { session.prepare_backup("grain").await })
    };

    let browser = start();
    let first = tokio::time::timeout(Duration::from_secs(10), pending.recv())
        .await
        .unwrap()
        .unwrap();
    first.start_admission.send(()).unwrap();
    assert!(first.admitted.await.unwrap());
    assert_eq!(browser.await.unwrap().unwrap(), first.id);
    assert!(backups
        .find_one(doc! {"_id":first.id,"state":"ready"})
        .await
        .unwrap()
        .is_some());

    let browser = start();
    let expired = tokio::time::timeout(Duration::from_secs(10), pending.recv())
        .await
        .unwrap()
        .unwrap();
    backups
        .update_one(
            doc! {"_id": &expired.id},
            doc! {"$set": {"expires": DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    expired.start_admission.send(()).unwrap();
    assert!(!expired.admitted.await.unwrap());
    assert_eq!(
        browser.await.unwrap().unwrap_err(),
        Error::BackupUnavailable.into()
    );
    assert!(backups
        .find_one(doc! {"_id":expired.id,"state":"cleanup"})
        .await
        .unwrap()
        .is_some());

    let browser = start();
    let delayed = tokio::time::timeout(Duration::from_secs(10), pending.recv())
        .await
        .unwrap()
        .unwrap();
    browser.abort();
    assert!(browser.await.unwrap_err().is_cancelled());
    assert!(session.file_jobs.try_lock(&delayed.id).is_none());
    // A different process retired this row before the backend registered this request.
    repo.abandon_backup(&delayed.id).await.unwrap();
    repo.finish_backup_cleanup(&delayed.id).await.unwrap();
    delayed.start_admission.send(()).unwrap();
    assert!(!delayed.admitted.await.unwrap());
    let _guard = tokio::time::timeout(Duration::from_secs(5), session.file_jobs.lock(&delayed.id))
        .await
        .unwrap();
    assert!(backups
        .find_one(doc! {"_id":delayed.id})
        .await
        .unwrap()
        .is_none());
    server.abort();
}
