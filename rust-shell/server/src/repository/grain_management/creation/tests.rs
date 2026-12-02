use super::*;
use crate::{
    backend::Backend,
    cleanup,
    oauth::{Provider, Service},
    repository::test_replica::fixture,
    resources::Action,
    sandstorm_capnp::{backend_capnp::backend, supervisor_capnp::supervisor},
    session::Session,
    shell_capnp::{app_action_handle, result, FailureCode},
};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
use std::{rc::Rc, time::Duration};
use tokio::{
    net::UnixListener,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct Supervisor;
impl supervisor::Server for Supervisor {}
enum Event {
    Start(String, oneshot::Sender<()>),
    Delete(String),
}
type Holds = Rc<std::cell::RefCell<std::collections::HashSet<String>>>;
struct Hold(Holds, String);
impl crate::sandstorm_capnp::util_capnp::handle::Server for Hold {}
impl Drop for Hold {
    fn drop(&mut self) {
        self.0.borrow_mut().remove(&self.1);
    }
}
struct Stub(mpsc::UnboundedSender<Event>, Holds);
impl backend::Server for Stub {
    async fn try_hold_grain_creation(
        self: Rc<Self>,
        p: backend::TryHoldGrainCreationParams,
        mut r: backend::TryHoldGrainCreationResults,
    ) -> capnp::Result<()> {
        let id = p.get()?.get_grain_id()?.to_str()?.to_owned();
        if self.1.borrow_mut().insert(id.clone()) {
            r.get()
                .set_hold(capnp_rpc::new_client(Hold(self.1.clone(), id)));
        }
        Ok(())
    }
    async fn start_grain(
        self: Rc<Self>,
        p: backend::StartGrainParams,
        mut r: backend::StartGrainResults,
    ) -> capnp::Result<()> {
        let p = p.get()?;
        assert!(p.get_is_new());
        assert!(!p.get_dev_mode());
        assert!(!p.get_mount_proc());
        assert_eq!(p.get_package_id()?.to_str()?, "app-package");
        let cmd = p.get_command()?;
        assert_eq!(
            cmd.get_deprecated_executable_path()?.to_str()?,
            "bin/create"
        );
        assert_eq!(cmd.get_argv()?.get(0)?.to_str()?, "--new");
        assert_eq!(cmd.get_environ()?.get(0).get_key()?.to_str()?, "LANG");
        let (go, wait) = oneshot::channel();
        self.0
            .send(Event::Start(p.get_grain_id()?.to_str()?.into(), go))
            .ok()
            .unwrap();
        wait.await
            .map_err(|_| capnp::Error::disconnected("lost startup acknowledgement".into()))?;
        r.get().set_supervisor(capnp_rpc::new_client(Supervisor));
        Ok(())
    }
    async fn delete_grain(
        self: Rc<Self>,
        p: backend::DeleteGrainParams,
        _: backend::DeleteGrainResults,
    ) -> capnp::Result<()> {
        self.0
            .send(Event::Delete(p.get()?.get_grain_id()?.to_str()?.into()))
            .ok()
            .unwrap();
        Ok(())
    }
}

async fn rpc_create(
    session: &Session,
    key: &str,
) -> capnp::Result<Result<String, (FailureCode, String)>> {
    let client: app_action_handle::Client = capnp_rpc::new_client(Action {
        session: session.clone(),
        key: key.into(),
    });
    let mut req = client.create_request();
    req.get().set_title("  My new grain  ");
    let response = req.send().promise.await?;
    Ok(match response.get()?.get_result()?.which()? {
        result::Value(v) => Ok(v?.get_grain_id()?.to_str()?.into()),
        result::Failure(f) => {
            let f = f?;
            Err((f.get_code()?, f.get_message()?.to_str()?.into()))
        }
        result::Unset(()) => panic!("missing result"),
    })
}

async fn seed(repo: &Repository) -> (String, String) {
    let login = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    repo.db
        .collection::<Document>("packages")
        .insert_one(doc! {"_id":"app-package","status":"ready","appId":"app",
        "manifest":{"appVersion":4,"continueCommand":{"argv":["bin/resume"]}}})
        .await
        .unwrap();
    repo.db.collection::<Document>("userActions").insert_one(doc! {"_id":"action","userId":&owner,"appId":"app","packageId":"app-package",
        "command":{"executablePath":"bin/create","args":["--new"],"environ":[{"key":"LANG","value":"C"}]}}).await.unwrap();
    repo.db
        .collection::<Document>("settings")
        .insert_one(doc! {"_id":"quotaEnabled","value":true})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("plans")
        .insert_one(doc! {"_id":"free","grains":2,"storage":100})
        .await
        .unwrap();
    (owner, login)
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set and backend socket"]
async fn creation_rpc_acknowledgement_quota_and_cleanup() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (dir, _mongo, repo) = fixture().await;
            let (owner, token) = seed(&repo).await;
            let path = dir.path().join("backend");
            let socket = UnixListener::bind(&path).unwrap();
            let (send, mut events) = mpsc::unbounded_channel();
            let server = tokio::task::spawn_local(async move {
                let holds = Holds::default();
                while let Ok((stream, _)) = socket.accept().await {
                    let (r, w) = stream.into_split();
                    let net = twoparty::VatNetwork::new(
                        r.compat(),
                        w.compat_write(),
                        Side::Server,
                        crate::transport::options(),
                    );
                    let service: backend::Client =
                        capnp_rpc::new_client(Stub(send.clone(), holds.clone()));
                    tokio::task::spawn_local(RpcSystem::new(Box::new(net), Some(service.client)));
                }
            });
            let origin = "https://example.org";
            let backend = Backend::new(path);
            let session = Session {
                github: Service::new(origin, Provider::Github),
                google: Service::new(origin, Provider::Google),
                oidc: Service::new(origin, Provider::Oidc),
                origin: origin.into(),
                file_jobs: Default::default(),
                backend: Some(backend.clone()),
                repository: Some(repo.clone()),
                bridge: None,
                token,
            };
            let users = repo.db.collection::<Document>("users");
            users
                .update_one(doc! {"_id":&owner}, doc! {"$unset":{"signupKey":1}})
                .await
                .unwrap();
            let (code, message) = rpc_create(&session, "action").await.unwrap().unwrap_err();
            assert_eq!(code, FailureCode::PermissionDenied);
            assert!(message.contains("create grains"));
            users
                .update_one(doc! {"_id":&owner}, doc! {"$set":{"signupKey":"invited"}})
                .await
                .unwrap();
            repo.db
                .collection::<Document>("userActions")
                .insert_one(doc! {"_id":"foreign","userId":"other","packageId":"app-package"})
                .await
                .unwrap();
            assert_eq!(
                rpc_create(&session, "foreign")
                    .await
                    .unwrap()
                    .unwrap_err()
                    .0,
                FailureCode::NotFound
            );
            assert!(events.try_recv().is_err());
            assert!(repo
                .grain_creation_page(None)
                .await
                .unwrap()
                .jobs
                .is_empty());

            let new_request = |s: Session| {
                tokio::task::spawn_local(async move { rpc_create(&s, "action").await })
            };
            let request = new_request(session.clone());
            let Event::Start(id, ack) = timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("expected start")
            };
            assert_eq!(id.len(), 22);
            assert!(id
                .bytes()
                .all(|b| b"23456789ABCDEFGHJKLMNPQRSTWXYZabcdefghijkmnopqrstuvwxyz".contains(&b)));
            let cleanup =
                tokio::task::spawn_local(cleanup::run(repo.clone(), backend, Default::default()));
            assert!(repo
                .grain_deletion_page(None)
                .await
                .unwrap()
                .jobs
                .is_empty());
            let row = repo
                .grain_creation_page(None)
                .await
                .unwrap()
                .jobs
                .pop()
                .unwrap();
            assert!(matches!(
                cleanup::recover_grain_creation(&repo, session.backend.as_ref().unwrap(), &row)
                    .await,
                Err(cleanup::Error::Busy)
            ));
            assert!(repo
                .find("grains", doc! {"_id":&id})
                .await
                .unwrap()
                .is_none());
            repo.report_grain_size(&id, 100).await.unwrap();
            assert!(timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err());
            ack.send(()).unwrap();
            assert_eq!(request.await.unwrap().unwrap().unwrap(), id);
            let grain = repo
                .find("grains", doc! {"_id":&id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(grain.get_str("title").unwrap(), "My new grain");
            assert_eq!(grain.get_str("userId").unwrap(), owner);
            assert_eq!(grain.get_i64("size").unwrap(), 100);
            let identity = grain.get_str("identityId").unwrap();
            assert_eq!(identity.len(), 64);
            assert!(identity.bytes().all(|b| b"0123456789abcdef".contains(&b)));
            assert!(grain.get_bool("private").unwrap());
            assert!(repo
                .grain_creation_page(None)
                .await
                .unwrap()
                .jobs
                .is_empty());
            let (code, message) = rpc_create(&session, "action").await.unwrap().unwrap_err();
            assert_eq!(code, FailureCode::QuotaExceeded);
            assert!(!message.contains("restore"));
            repo.report_grain_size(&id, 0).await.unwrap();

            let failed = new_request(session.clone());
            let Event::Start(doomed, ack) = events.recv().await.unwrap() else {
                panic!("expected start")
            };
            drop(ack);
            assert!(failed.await.unwrap().is_err());
            let Event::Delete(removed) = timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("start replayed")
            };
            assert_eq!(removed, doomed);
            assert!(repo
                .find("grains", doc! {"_id":&doomed})
                .await
                .unwrap()
                .is_none());
            server.abort();
            cleanup.abort();
        })
        .await;
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn concurrent_reservations_consume_only_available_slots_and_recover_after_restart() {
    let (_dir, _mongo, repo) = fixture().await;
    let (owner, token) = seed(&repo).await;
    let ids = [
        Repository::new_grain_id().unwrap(),
        Repository::new_grain_id().unwrap(),
        Repository::new_grain_id().unwrap(),
    ];
    let attempts = futures::future::join_all(
        ids.iter()
            .map(|id| repo.reserve_grain_creation(&token, "action", id)),
    )
    .await;
    let plans: Vec<_> = attempts
        .into_iter()
        .filter_map(|r| match r {
            Ok(plan) => Some(plan),
            Err(Error::RestoreQuotaExceeded) => None,
            Err(e) => panic!("unexpected creation failure {e}"),
        })
        .collect();
    assert_eq!(plans.len(), 2);
    let jobs = repo.grain_creation_page(None).await.unwrap().jobs;
    assert_eq!(jobs.len(), 2);
    assert!(repo
        .grain_deletion_page(None)
        .await
        .unwrap()
        .jobs
        .is_empty());
    let published = &plans[0];
    repo.publish_grain_creation(&token, "action", "Grain", published)
        .await
        .unwrap();

    let published_row = repo
        .find("grains", doc! {"_id":&published.start.grain})
        .await
        .unwrap()
        .unwrap();
    assert!(!published_row.contains_key("size"));
    assert!(repo
        .unmeasured_grains(&owner)
        .await
        .unwrap()
        .contains(&published.start.grain));

    repo.db
        .collection::<Document>("plans")
        .update_one(doc! {"_id":"free"}, doc! {"$set":{"grains":1}})
        .await
        .unwrap();
    assert!(matches!(
        repo.publish_grain_creation(&token, "action", "Reduced quota", &plans[1])
            .await,
        Err(Error::RestoreQuotaExceeded)
    ));
    // Admission failure rolls back consumption of the slot for cleanup.
    assert_eq!(repo.grain_creation_page(None).await.unwrap().jobs.len(), 1);

    // A worker scanning on restart also handles stale reads from before publication.
    for job in jobs {
        repo.abandon_grain_creation(&job.grain_id, &owner)
            .await
            .unwrap();
    }
    let deletes = repo.grain_deletion_page(None).await.unwrap().jobs;
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].grain_id, plans[1].start.grain);
    assert!(repo
        .publish_grain_creation(&token, "action", "Late", &plans[1])
        .await
        .is_err());
    assert!(repo
        .find("grains", doc! {"_id":&published.start.grain})
        .await
        .unwrap()
        .is_some());
}

#[test]
fn classic_commands_prefer_modern_fields() {
    let row = doc! {"args":["obsolete"],"argv":["modern"],"executablePath":"old","deprecatedExecutablePath":"bin/current"};
    let command = Command::read(&row).unwrap();
    assert_eq!(command.argv, ["modern"]);
    assert_eq!(command.executable, "bin/current");
    let classic = Command::read(&doc! {"args":["legacy"],"executablePath":"bin/legacy"}).unwrap();
    assert_eq!(classic.argv, ["legacy"]);
    assert_eq!(classic.executable, "bin/legacy");
}
