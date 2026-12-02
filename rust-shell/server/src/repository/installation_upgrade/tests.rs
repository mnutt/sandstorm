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
            "_id":"upgrade","userId":&owner,"appId":"app","packageId":"old","appVersion":1
        })
        .await
        .unwrap();
    (token, owner, pkg)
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
        ("upgrade", "viewer"),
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
    for id in ["upgrade", "trash", "suspend", "keep"] {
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
