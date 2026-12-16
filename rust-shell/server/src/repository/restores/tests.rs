use super::*;
use axum::body::{Body, Bytes};
use futures::StreamExt;
use std::{convert::Infallible, time::Duration};

#[tokio::test]
#[ignore = "owns a disposable MongoDB replica set"]
async fn restore_upload_releases_a_stalled_body_on_cancel_expiry_and_logout() {
    let (dir, _mongod, repo) = super::super::test_replica::fixture().await;
    let cookie = super::super::hash("restore-login");
    let users = repo.db.collection::<Document>("users");
    let sessions = repo.db.collection::<Document>("rustShellLinkedSessions");
    let backups = repo.db.collection::<Document>("rustShellBackups");
    let now = DateTime::now();
    users
        .insert_one(
            doc! {"_id":"owner","type":"account","loginCredentials":[],"signupKey":"invite",
            "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
        )
        .await
        .unwrap();
    sessions
        .insert_one(
            doc! {"_id":super::super::hash(&cookie),"accountId":"owner","loginHash":"login",
            "expires":now.timestamp_millis()+3600000},
        )
        .await
        .unwrap();
    let mut health = repo.grain_session_changes.subscribe();
    health.wait_for(|s| s.ready).await.unwrap();
    let jobs = crate::file_jobs::FileJobs::default();
    for action in ["pause", "cancel", "expire", "logout"] {
        let id = repo.prepare_restore(&cookie).await.unwrap();
        let body = futures::stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"partial"))])
            .chain(futures::stream::pending());
        let pause = tokio_util::sync::CancellationToken::new();
        let write = crate::restore::store_upload_until(
            &repo,
            &jobs,
            dir.path(),
            &cookie,
            &id,
            Body::from_stream(body),
            &pause,
        );
        let stop = async {
            let path = dir.path().join(&id);
            while tokio::fs::metadata(&path)
                .await
                .map(|m| m.len())
                .unwrap_or(0)
                == 0
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(jobs.try_lock(&id).is_none());
            match action {
                "pause" => pause.cancel(),
                "cancel" => repo.cancel_restore_upload(&cookie, &id).await.unwrap(),
                "expire" => {
                    backups.update_one(doc!{"_id":&id},doc!{"$set":{"expires":DateTime::from_millis(DateTime::now().timestamp_millis()+100)}}).await.unwrap();
                }
                _ => {
                    sessions
                        .delete_one(doc! {"_id":super::super::hash(&cookie)})
                        .await
                        .unwrap();
                }
            }
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(write, stop) })
                .await
                .unwrap();
        assert!(result.is_err());
        assert!(jobs.try_lock(&id).is_some());
        assert!(backups
            .find_one(doc! {"_id":&id,"state":BackupState::Cleanup})
            .await
            .unwrap()
            .is_some());
    }
}
