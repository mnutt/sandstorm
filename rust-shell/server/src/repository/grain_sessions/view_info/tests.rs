use super::*;
use crate::repository::test_replica::fixture;

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn stale_launch_cannot_replace_view_info_or_prove_access() {
    let (_dir, _mongo, repo) = fixture().await;
    let token = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    let grains = repo.db.collection::<Document>("grains");
    let packages = repo.db.collection::<Document>("packages");
    let dev = repo.db.collection::<Document>("devpackages");
    let manifest = doc! {"continueCommand":{"argv":["/app"]}};
    for id in ["p1", "p2"] {
        packages
            .insert_one(doc! {"_id":id,"status":"ready","manifest":&manifest})
            .await
            .unwrap();
    }
    let key = doc! {"_id":"grain"};
    grains.insert_one(doc! {"_id":"grain","userId":&owner,"appId":"app","packageId":"p1","identityId":"a".repeat(64)}).await.unwrap();
    let view = repo
        .issue_account_session(&token, "grain", "https://example.org")
        .await
        .unwrap();
    let launch = || repo.app_launch(&view.lease, &view.origin);
    let old = launch().await.unwrap();
    let info = doc! {"roles":[],"appTitle":"title","grainIcon":"icon"};
    repo.cache_view_info(&old, &info).await.unwrap();
    let cached = || async {
        grains
            .find_one(key.clone())
            .await
            .unwrap()
            .unwrap()
            .get_document("cachedViewInfo")
            .unwrap()
            .clone()
    };
    assert_eq!(cached().await, doc! {"roles":[]});
    let reject = async |stale: &AppLaunch| {
        assert_eq!(
            repo.cache_view_info(stale, &doc! {"stale":true}).await,
            Err(Error::GrainUnavailable)
        );
        assert!(repo
            .gateway_permissions(&view.lease, stale, &info, 0)
            .await
            .is_err());
    };
    for update in [
        doc! {"rustPendingUpgrade":true},
        doc! {"rustUpgradeGeneration":1},
        doc! {"packageSalt":"salt"},
        doc! {"packageId":"p2"},
    ] {
        let before = launch().await.unwrap();
        grains
            .update_one(key.clone(), doc! {"$set":&update})
            .await
            .unwrap();
        reject(&before).await;
        if update.contains_key("rustPendingUpgrade") {
            grains
                .update_one(key.clone(), doc! {"$unset":{"rustPendingUpgrade":1}})
                .await
                .unwrap();
        }
    }
    let installed = launch().await.unwrap();
    let proof = repo
        .session_proof(&view.lease, &installed, info.clone(), 0)
        .await
        .unwrap();
    let hash = crate::repository::token_hash("generation-test-api");
    repo.db
        .collection::<Document>("apiTokens")
        .insert_one(doc! {"_id":&hash,"accountId":&owner,
        "grainId":"grain","forSharing":true,"roleAssignment":{"allAccess":null}})
        .await
        .unwrap();
    let api = repo.api_launch(&hash).await.unwrap();
    repo.gateway_permissions(&hash, &api, &info, 0)
        .await
        .unwrap();
    dev.insert_one(doc! {"_id":"mount","appId":"app","manifest":manifest,"timestamp":1})
        .await
        .unwrap();
    let mounted = launch().await.unwrap();
    let current = doc! {"roles":[{"title":"dev"}]};
    repo.cache_view_info(&mounted, &current).await.unwrap();
    // The previous opener returns getViewInfo only after the new opener has cached its roles.
    reject(&installed).await;
    assert_eq!(
        repo.cache_view_info(&api, &info).await,
        Err(Error::GrainUnavailable)
    );
    assert!(repo
        .gateway_permissions(&hash, &api, &info, 0)
        .await
        .is_err());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        repo.app_revoked(&view.lease, &installed, proof),
    )
    .await
    .unwrap();
    assert_eq!(
        cached().await,
        doc! {"roles":current.get_array("roles").unwrap(), "rustActivitySchemaGeneration":1i64}
    );
    dev.update_one(doc! {"_id":"mount"}, doc! {"$inc":{"rustViewRevision":1}})
        .await
        .unwrap();
    reject(&mounted).await;
    let refreshed = launch().await.unwrap();
    dev.delete_one(doc! {"_id":"mount"}).await.unwrap();
    reject(&refreshed).await;
    assert_eq!(
        cached().await,
        doc! {"roles":current.get_array("roles").unwrap(), "rustActivitySchemaGeneration":1i64}
    );
    let restored = launch().await.unwrap();
    repo.cache_view_info(&restored, &info).await.unwrap();
    assert!(repo
        .gateway_permissions(&view.lease, &restored, &info, 0)
        .await
        .is_ok());
}
