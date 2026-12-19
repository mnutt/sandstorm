use super::*;
use crate::repository::test_replica::fixture;

#[tokio::test]
#[ignore = "owns an isolated MongoDB replica set"]
async fn admission_stops_at_the_live_grain_threshold() {
    let (_dir, _mongo, repo) = fixture().await;
    let db = &repo.db;
    let token = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    db.collection::<Document>("settings")
        .insert_one(doc! {"_id":"quotaEnabled","value":true})
        .await
        .unwrap();
    db.collection::<Document>("plans")
        .insert_one(doc! {"_id":"free","grains":2.5,"storage":100})
        .await
        .unwrap();
    db.collection::<Document>("grains")
        .insert_many((0..100).map(|n| doc! {"_id":format!("live-{n:03}"),"userId":&owner}))
        .await
        .unwrap();

    let reservations = ["rustShellPendingGrainDeletes", "rustShellBackups"];
    db.run_command(doc! {
        "profile": 2,
        "filter": {"command.aggregate": {"$in": ["grains", reservations[0], reservations[1]]}}
    })
    .await
    .unwrap();
    assert!(matches!(
        repo.prepare_restore(&token).await,
        Err(Error::RestoreQuotaExceeded)
    ));
    let profile = db.collection::<Document>("system.profile");
    let row = profile
        .find_one(doc! {"command.aggregate":"grains"})
        .await
        .unwrap()
        .unwrap();
    let pipeline = row
        .get_document("command")
        .unwrap()
        .get_array("pipeline")
        .unwrap();
    assert!(pipeline.iter().any(|stage| stage
        .as_document()
        .and_then(|s| s.get("$limit"))
        .and_then(Bson::as_i64)
        == Some(3)));
    let reservation_reads = profile
        .count_documents(doc! {"command.aggregate": {"$in": reservations.to_vec()}})
        .await
        .unwrap();
    assert_eq!(reservation_reads, 0);
}

#[tokio::test]
#[ignore = "owns an isolated MongoDB replica set"]
async fn resume_uses_the_owners_cached_quota_when_directory_lookup_fails() {
    let (_dir, _mongo, repo) = fixture().await;
    let login = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    let users = repo.db.collection::<Document>("users");
    users
        .update_one(
            doc! {"_id":&owner},
            doc! {"$set":{"cachedStorageQuota":100_i64}},
        )
        .await
        .unwrap();
    repo.db
        .collection::<Document>("settings")
        .insert_many([
            doc! {"_id":"quotaEnabled","value":true},
            doc! {"_id":"quotaLdapEnabled","value":true},
            doc! {"_id":"quotaLdapAttribute","value":"storage"},
        ])
        .await
        .unwrap();
    let check = || async {
        let mut snapshot = repo.gateway_snapshot().await?;
        repo.check_start_quota(&mut snapshot, &owner).await
    };
    assert!(matches!(check().await, Err(Error::ResumeQuotaRefresh(id)) if id == owner));
    repo.with_resume_quota(check).await.unwrap();
    let before = users.find_one(doc! {"_id":&owner}).await.unwrap().unwrap();
    repo.with_resume_quota(check).await.unwrap();
    let after = users.find_one(doc! {"_id":owner}).await.unwrap().unwrap();
    assert_eq!(after.get_i64("cachedStorageQuota").unwrap(), 100);
    assert_eq!(
        before.get_datetime("rustLdapQuotaCheckedAt").unwrap(),
        after.get_datetime("rustLdapQuotaCheckedAt").unwrap()
    );
}
