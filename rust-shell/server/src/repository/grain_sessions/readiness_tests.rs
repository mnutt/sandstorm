use super::*;
use crate::{app_router::Router, backend::Backend, sandstorm_capnp::backend_capnp::gateway_router};
use std::time::Duration;

struct LegacyRouter;
impl gateway_router::Server for LegacyRouter {}

#[tokio::test]
#[ignore = "owns an isolated mongod replica set"]
async fn failed_browser_open_wakes_waiters_and_a_new_attempt_can_succeed() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
            repo.grain_session_changes
                .subscribe()
                .wait_for(|s| s.ready)
                .await
                .unwrap();
            let id = "ro-waiting";
            let sessions = repo.db.collection::<Document>("sessions");
            sessions.insert_one(doc! {
            "_id":id,"hostId":"waiting","rustShellSession":true,"rustOwnerLogin":"expired-login",
            "rustShellLeaseExpires":DateTime::now().timestamp_millis()+60_000,"hasLoaded":false,
        }).await.unwrap();
            let router: gateway_router::Client = capnp_rpc::new_client(Router {
                repo: repo.clone(),
                backend: Backend::new(dir.path().join("unused")),
                legacy: capnp_rpc::new_client(LegacyRouter),
                dns: Default::default(),
            });
            let open = |base: &str| {
                let mut call = router.open_ui_session_request();
                call.get().set_session_cookie(id);
                call.get().init_params().set_base_path(base);
                call.send().promise
            };
            let origin = "https://ui-waiting.example.org";
            let first = repo.begin_browser_open(id, origin).await.unwrap();
            let wait = repo.session_response(id, None);
            tokio::pin!(wait);
            assert!(open("https://wrong.example.org").await.is_err());
            let row = sessions.find_one(doc! {"_id":id}).await.unwrap().unwrap();
            assert_eq!(row.get_str("rustOpenAttempt").unwrap(), first);
            assert!(tokio::time::timeout(Duration::from_millis(75), &mut wait)
                .await
                .is_err());
            // Correct origin, but authority no longer admits the frame.
            assert!(open(origin).await.is_err());
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), wait)
                    .await
                    .unwrap(),
                Err(Error::GrainUnavailable)
            );

            for error in [Error::AppNotInstalled, Error::DevAppNotMounted] {
                let attempt = repo.begin_browser_open(id, origin).await.unwrap();
                repo.finish_browser_open(id, &attempt, Err(error.clone()))
                    .await
                    .unwrap();
                assert_eq!(repo.session_response(id, None).await, Err(error));
            }
            let retry = repo.begin_browser_open(id, origin).await.unwrap();
            for result in [Ok(()), Err(Error::DevAppNotMounted)] {
                repo.finish_browser_open(id, &first, result).await.unwrap();
            }
            let retry_wait = repo.session_response(id, None);
            tokio::pin!(retry_wait);
            assert!(
                tokio::time::timeout(Duration::from_millis(75), &mut retry_wait)
                    .await
                    .is_err()
            );
            repo.finish_browser_open(id, &retry, Ok(())).await.unwrap();
            tokio::time::timeout(Duration::from_secs(3), retry_wait)
                .await
                .unwrap()
                .unwrap();
        })
        .await;
}
