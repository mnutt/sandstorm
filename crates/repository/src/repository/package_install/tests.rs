use super::*;
use crate::repository::{hash, test_replica::fixture};
use std::time::Duration;

#[tokio::test]
#[ignore = "owns a disposable MongoDB replica set"]
async fn cutover_preserves_owners_and_pages_pending_work() {
    let (_dir, _mongo, repo) = fixture().await;
    let packages = repo.db.collection::<Document>("packages");
    for state in PENDING.into_iter().chain(["ready", "failed", "delete"]) {
        packages.insert_one(doc!{"_id":state,"status":state,"url":"https://example.org/pkg","isAutoUpdated":true}).await.unwrap();
    }
    packages
        .insert_one(doc! {"_id":"native","status":"verify","rustShellInstaller":"original"})
        .await
        .unwrap();
    assert_eq!(repo.package_jobs().await.unwrap().len(), 1);
    repo.adopt_classic_package_jobs().await.unwrap();
    let adopted = repo.package_jobs().await.unwrap();
    assert_eq!(adopted.len(), 5);
    assert_eq!(
        adopted
            .iter()
            .find(|job| job.id == "native")
            .unwrap()
            .generation,
        "original"
    );
    for state in PENDING {
        let row = packages
            .find_one(doc! {"_id":state})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.get_str("status").unwrap(), state);
        assert_eq!(row.get_str("url").unwrap(), "https://example.org/pkg");
        assert!(row.get_bool("isAutoUpdated").unwrap());
        assert!(!row.get_str("rustShellInstaller").unwrap().is_empty());
    }
    repo.adopt_classic_package_jobs().await.unwrap();
    assert!(adopted == repo.package_jobs().await.unwrap());
    let first = repo.wait_for_package_jobs(&[], 2, "").await.unwrap();
    let next = repo
        .wait_for_package_jobs(&[], 2, &first[1].id)
        .await
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(next.len(), 2);
    assert!(first.iter().all(|job| !next.contains(job)));
    packages
        .insert_one(doc! {"_id":"aaa","status":"verify","rustShellInstaller":"lower"})
        .await
        .unwrap();
    let refill = repo
        .wait_for_package_jobs(&first[..1], 2, "")
        .await
        .unwrap();
    assert!(refill.contains(&first[0]));
}

#[tokio::test]
#[ignore = "owns a disposable MongoDB replica set"]
async fn upload_recovers_saved_bytes_and_fences_revocation() {
    let (_dir, _mongo, repo) = fixture().await;
    let packages = repo.db.collection::<Document>("packages");
    let users = repo.db.collection::<Document>("users");
    let now = DateTime::now();
    let token = "1".repeat(64);
    users
        .insert_one(
            doc! {"_id":"owner","type":"account","signupKey":"invite","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
        )
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .insert_one(doc! {"_id":hash(&token),
        "accountId":"owner","loginHash":"login","expires":now.timestamp_millis()+3_600_000})
        .await
        .unwrap();
    let id = "a".repeat(32);
    let job = repo
        .reserve_package_upload(&token, &id)
        .await
        .unwrap()
        .unwrap();
    assert!(repo.package_jobs().await.unwrap().is_empty());
    assert!(repo.reserve_package_upload(&token, &id).await.is_err());
    packages.update_one(doc!{"_id":&id},doc!{"$set":{"rustShellUploadUntil":DateTime::from_millis(DateTime::now().timestamp_millis()+300)}}).await.unwrap();
    let recovered = tokio::time::timeout(
        Duration::from_secs(5),
        repo.wait_for_package_jobs(&[], 4, ""),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(recovered == vec![job.clone()]);
    let mut message = capnp::message::Builder::new_default();
    message
        .init_root::<crate::sandstorm_capnp::package_capnp::manifest::Builder>()
        .set_app_version(1);
    let info = VerifiedPackage {
        id: id.clone(),
        app_id: "app".into(),
        manifest: capnp::serialize::write_message_to_words(&message),
        fingerprint: String::new(),
    };
    users
        .update_one(doc! {"_id":"owner"}, doc! {"$unset":{"signupKey":""}})
        .await
        .unwrap();
    let other = "b".repeat(32);
    assert!(matches!(
        repo.reserve_package_upload(&token, &other).await,
        Err(Error::PackageUploadForbidden)
    ));
    assert!(packages
        .find_one(doc! {"_id":other})
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        repo.publish_package(&job, &info).await,
        Err(Error::PackageUploadForbidden)
    ));
    repo.fail_uploaded_package(&job, Some("app"), "revoked")
        .await
        .unwrap();
    assert!(packages
        .find_one(doc! {"_id":&id,"status":"failed","rustShellUploadCleanup":true,"appId":"app"})
        .await
        .unwrap()
        .is_some());
    users
        .update_one(doc! {"_id":"owner"}, doc! {"$set":{"signupKey":"invite"}})
        .await
        .unwrap();
    let retry = repo
        .reserve_package_upload(&token, &id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(retry.generation, job.generation);
    repo.fail_uploaded_package(&job, None, "stale")
        .await
        .unwrap();
    repo.publish_package(&retry, &info).await.unwrap();
    let ready = packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    assert_eq!(ready.get_str("status").unwrap(), "ready");
    assert!(!ready.contains_key("rustShellUploadSession"));
    assert!(repo
        .reserve_package_upload(&token, &id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap(),
        ready
    );
    let missing = "c".repeat(32);
    repo.request_package(&token, &missing, "", false)
        .await
        .unwrap();
    assert!(repo
        .reserve_package_upload(&token, &missing)
        .await
        .unwrap()
        .is_some());
    packages
        .update_one(doc! {"_id":&id}, doc! {"$set":{"status":"delete"}})
        .await
        .unwrap();
    assert!(repo.reserve_package_upload(&token, &id).await.is_err());
}
