use super::*;
use crate::repository::test_replica::fixture;

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn failed_upload_cleanup_preserves_references_without_publishing() {
    let (_dir, _process, repo) = fixture().await;
    let packages = repo.db.collection::<Document>("packages");
    let notices = repo.db.collection::<Document>("notifications");
    packages
        .insert_many([
            doc! {"_id":"unknown","status":"failed","rustShellUploadCleanup":true},
            doc! {"_id":"known","appId":"app","status":"failed","rustShellUploadCleanup":true},
            doc! {"_id":"ordinary","status":"failed"},
        ])
        .await
        .unwrap();
    notices
        .insert_many([
            doc! {"appUpdates":{"app":{"packageId":"known"},"other":{"packageId":"unknown"}}},
            doc! {"appUpdates":"legacy"},
        ])
        .await
        .unwrap();
    for id in ["unknown", "known", "ordinary"] {
        assert!(repo.claim_package_delete(id).await.unwrap().is_none());
    }
    assert_eq!(
        packages
            .count_documents(doc! {"status":"failed"})
            .await
            .unwrap(),
        3
    );
    notices.delete_many(doc! {}).await.unwrap();
    for id in ["unknown", "known"] {
        let claim = repo.claim_package_delete(id).await.unwrap().unwrap();
        repo.finish_package_delete(&claim).await.unwrap();
    }
    assert_eq!(packages.count_documents(doc! {}).await.unwrap(), 1);
}
