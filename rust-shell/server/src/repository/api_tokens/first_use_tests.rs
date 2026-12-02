use super::*;
use crate::repository::{test_replica::fixture, SharedMount};
use std::time::Duration;

#[tokio::test]
#[ignore = "owns an isolated mongod replica set"]
async fn gateway_first_use_is_atomic_across_api_and_browser_admission() {
    let (_dir, _mongo, repo) = fixture().await;
    tokio::time::timeout(
        Duration::from_secs(5),
        repo.grain_session_changes.subscribe().wait_for(|s| s.ready),
    )
    .await
    .unwrap()
    .unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    let packages = repo.db.collection::<Document>("packages");
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {
            "_id":"shared","userId":"owner","appId":"app","packageId":"package","private":true
        })
        .await
        .unwrap();
    let secret = "gateway-first-use";
    let hash = token_hash(secret);
    let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 60000);
    tokens
        .insert_many([
            doc! {"_id":"parent","grainId":"shared","accountId":"owner","expiresIfUnused":expires},
            doc! {"_id":&hash,"parentToken":"parent","accountId":"owner","grainId":"shared",
            "forSharing":true,"expiresIfUnused":expires},
        ])
        .await
        .unwrap();
    let view = repo
        .issue_shared_session(
            secret,
            "scope",
            SharedMount {
                origin: "https://example.org",
                domain: None,
                cookie: None,
            },
            None,
        )
        .await
        .unwrap()
        .unwrap();
    // A valid link can fail later in preparation, e.g. when its package is unavailable.
    assert!(repo.app_launch(&view.lease, &view.origin).await.is_err());
    assert!(repo.api_launch(&hash).await.is_err());
    assert_eq!(
        tokens
            .count_documents(doc! {"expiresIfUnused":expires})
            .await
            .unwrap(),
        2
    );
    packages.insert_one(doc! {"_id":"package","status":"ready","manifest":{"continueCommand":{"argv":["/app"]}}}).await.unwrap();
    let (opening, basic_proof) = repo.observed_api_launch(&hash).await.unwrap();
    let pending = repo.app_revoked(&hash, &opening, basic_proof);
    tokio::pin!(pending);
    assert!(futures::poll!(&mut pending).is_pending());
    tokens
        .update_one(doc! {"_id":"parent"}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), &mut pending)
        .await
        .expect("a pending open observes loss of its parent grant before ViewInfo");
    tokens
        .update_one(doc! {"_id":"parent"}, doc! {"$unset":{"revoked":1}})
        .await
        .unwrap();
    let browser = repo.app_launch(&view.lease, &view.origin).await.unwrap();
    let api = repo.api_launch(&hash).await.unwrap();
    assert_eq!(
        tokens
            .count_documents(doc! {"expiresIfUnused":expires})
            .await
            .unwrap(),
        2
    );
    let browser_proof = repo
        .session_proof(&view.lease, &browser, doc! {}, 0)
        .await
        .unwrap();
    let api_proof = repo.session_proof(&hash, &api, doc! {}, 0).await.unwrap();
    let browser_admission = browser_proof.bearer_admission();
    let api_admission = api_proof.bearer_admission();
    // Time can pass while the backend creates the session. Both gateways must
    // reject final admission without spending the other token's deadline.
    tokens
        .update_one(
            doc! {"_id":"parent"},
            doc! {"$set":{"expiresIfUnused":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    let info = Document::new();
    assert!(repo
        .admit_gateway_bearer(&view.lease, &browser, &info, &[], &browser_admission)
        .await
        .is_err());
    assert!(repo
        .admit_gateway_bearer(&hash, &api, &info, &[], &api_admission)
        .await
        .is_err());
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":&hash,"expiresIfUnused":expires})
            .await
            .unwrap(),
        1
    );
    let short_deadline = DateTime::from_millis(DateTime::now().timestamp_millis() + 2_000);
    tokens
        .update_many(
            doc! {"_id":{"$in":["parent",&hash]}},
            doc! {"$set":{"expiresIfUnused":short_deadline}},
        )
        .await
        .unwrap();
    let browser = Box::pin(repo.app_launch(&view.lease, &view.origin))
        .await
        .unwrap();
    let api = Box::pin(repo.api_launch(&hash)).await.unwrap();
    assert_eq!(browser.expires, short_deadline.timestamp_millis());
    assert_eq!(api.expires, i64::MAX);
    let browser_proof = Box::pin(repo.session_proof(&view.lease, &browser, doc! {}, 0))
        .await
        .unwrap();
    let api_proof = Box::pin(repo.session_proof(&hash, &api, doc! {}, 0))
        .await
        .unwrap();
    let ba = browser_proof.bearer_admission();
    let aa = api_proof.bearer_admission();
    let mut browser_revoked = Box::pin(repo.app_revoked(&view.lease, &browser, browser_proof));
    let mut api_revoked = Box::pin(repo.app_revoked(&hash, &api, api_proof));
    let opens = async {
        let (browser, api) = tokio::join!(
            Box::pin(repo.admit_gateway_bearer(&view.lease, &browser, &info, &[], &ba)),
            Box::pin(repo.admit_gateway_bearer(&hash, &api, &info, &[], &aa)),
        );
        browser.unwrap();
        api.unwrap();
        let remaining = short_deadline.timestamp_millis() - DateTime::now().timestamp_millis();
        tokio::time::sleep(Duration::from_millis(remaining.max(0) as u64 + 100)).await;
    };
    tokio::select! {
        biased;
        _ = &mut browser_revoked => panic!("browser observer ended at the spent deadline"),
        _ = &mut api_revoked => panic!("API observer ended at the spent deadline"),
        _ = opens => {}
    }
    assert_eq!(
        tokens
            .count_documents(doc! {"expiresIfUnused":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    // A second opener can find that another opener has already spent all the
    // first-use deadlines. Ordinary expiry still governs its final admission.
    tokens
        .update_one(
            doc! {"_id":"parent"},
            doc! {"$set":{"expires":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    assert!(repo
        .admit_gateway_bearer(&hash, &api, &info, &[], &api_admission)
        .await
        .is_err());
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(browser_revoked, api_revoked);
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "owns an isolated mongod replica set and a temporary backend socket"]
async fn pending_api_open_releases_backend_on_cancellation_and_revocation() {
    use crate::{
        app_router::Router,
        backend::Backend,
        sandstorm_capnp::backend_capnp::{backend, gateway_router},
    };
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty, RpcSystem};
    use std::rc::Rc;
    use tokio::{net::UnixListener, sync::oneshot};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct Stalled(tokio::sync::Notify);
    impl backend::Server for Stalled {
        async fn start_grain(
            self: Rc<Self>,
            _: backend::StartGrainParams,
            _: backend::StartGrainResults,
        ) -> capnp::Result<()> {
            self.0.notify_one();
            std::future::pending().await
        }
    }
    struct Legacy;
    impl gateway_router::Server for Legacy {}

    let (dir, _mongo, repo) = fixture().await;
    let relay = dir.path().join("backend.sock");
    let listener = UnixListener::bind(&relay).unwrap();
    repo.grain_session_changes
        .subscribe()
        .wait_for(|s| s.ready)
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {
            "_id":"grain","userId":"owner","appId":"app","packageId":"pkg","private":true
        })
        .await
        .unwrap();
    repo.db.collection::<Document>("packages").insert_one(doc! {
        "_id":"pkg","appId":"app","status":"ready","manifest":{"continueCommand":{"argv":["/app"]}}
    }).await.unwrap();
    let key = "pending-open";
    let hash = token_hash(key);
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens
        .insert_one(doc! {"_id":&hash,"grainId":"grain","accountId":"owner","forSharing":true})
        .await
        .unwrap();

    let check = async {
        let router: gateway_router::Client = capnp_rpc::new_client(Router {
            repo,
            backend: Backend::new(relay),
            legacy: capnp_rpc::new_client(Legacy),
            dns: Default::default(),
        });
        for abandon in [true, false] {
            let mut request = router.open_api_session_request();
            request.get().set_api_token(key);
            let mut open = request.send().promise;
            let (stream, _) = tokio::select! {
                result = &mut open => panic!("open returned before backend connection: {:?}", result.err()),
                result = listener.accept() => result.unwrap(),
            };
            let stub = Rc::new(Stalled(Default::default()));
            let service: backend::Client = capnp_rpc::new_client_from_rc(stub.clone());
            let (r, w) = stream.into_split();
            let net = twoparty::VatNetwork::new(
                r.compat(),
                w.compat_write(),
                Side::Server,
                crate::transport::options(),
            );
            let (closed, disconnected) = oneshot::channel();
            tokio::task::spawn_local(async move {
                let _ = RpcSystem::new(Box::new(net), Some(service.client)).await;
                let _ = closed.send(());
            });
            tokio::select! {
                _ = stub.0.notified() => {},
                result = &mut open => panic!("backend did not stall: {:?}", result.err()),
            }
            if abandon {
                drop(open);
            } else {
                tokens
                    .update_one(doc! {"_id":&hash}, doc! {"$set":{"revoked":true}})
                    .await
                    .unwrap();
                assert_eq!(open.await.unwrap().get().unwrap().get_denial_status(), 403);
            }
            tokio::time::timeout(Duration::from_secs(3), disconnected)
                .await
                .expect("abandoned or revoked open retained backend")
                .unwrap();
        }
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(check),
    )
    .await
    .unwrap();
}
