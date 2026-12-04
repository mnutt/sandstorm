use super::*;
use crate::repository::{test_replica::fixture, UpgradeShutdown};

fn mount(id: &str, app: &str, command: &str) -> Change {
    Change::Insert(
        doc! {"_id":id,"appId":app,"mountProc":true,"rustMountId":ObjectId::new(),
        "manifest":{"continueCommand":{"argv":[command]}}},
    )
}

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn mount_changes_fence_only_grains_using_the_changed_mount() {
    let (_dir, _mongod, repo) = fixture().await;
    let db = &repo.db;
    let token = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    db.collection::<Document>("packages")
        .insert_one(doc! {
            "_id":"installed","status":"ready","manifest":{"continueCommand":{"argv":["installed"]}}
        })
        .await
        .unwrap();
    for (id, app) in [("grain", "app"), ("other", "other")] {
        db.collection::<Document>("grains")
            .insert_one(doc! {
                "_id":id,"publicId":id,"appId":app,"userId":&owner,"packageId":"installed",
                "cachedViewInfo":{"eventTypes":[{}]}
            })
            .await
            .unwrap();
    }
    let installed = repo.published_grain("grain").await.unwrap();
    let other = repo.published_grain("other").await.unwrap();
    let job = |generation| UpgradeShutdown {
        grain: "grain".into(),
        generation,
    };
    apply(db, "dev-a", &mount("dev-a", "app", "first"))
        .await
        .unwrap();
    assert!(repo.upgrade_pending(&job(1)).await.unwrap());
    assert!(!repo.publisher_current("grain", &installed).await.unwrap());
    assert!(repo.published_grain("grain").await.is_err());
    repo.finish_upgrade_shutdown(&job(1)).await.unwrap();
    let first = repo.published_grain("grain").await.unwrap();
    assert_eq!(first.package, "dev-a");
    assert_eq!(first.command.argv, ["first"]);
    assert!(first.mount_proc);
    assert_eq!(
        repo.activity_type_is_current("grain", 0, 1).await.unwrap(),
        None
    );

    let update = Change::Update(doc! {"manifest":{"continueCommand":{"argv":["changed"]}}});
    apply(db, "dev-a", &update).await.unwrap();
    repo.finish_upgrade_shutdown(&job(1)).await.unwrap();
    assert!(repo.upgrade_pending(&job(2)).await.unwrap());
    repo.finish_upgrade_shutdown(&job(2)).await.unwrap();
    let changed = repo.published_grain("grain").await.unwrap();
    assert_eq!(changed.generation, 2);
    assert_eq!(changed.command.argv, ["changed"]);
    apply(db, "dev-z", &mount("dev-z", "app", "shadow"))
        .await
        .unwrap();
    apply(db, "dev-z", &update).await.unwrap();
    apply(db, "dev-z", &Change::Remove).await.unwrap();
    assert!(repo.publisher_current("grain", &changed).await.unwrap());

    apply(db, "dev-a", &Change::Remove).await.unwrap();
    apply(db, "dev-a", &Change::Remove).await.unwrap();
    assert!(apply(db, "dev-a", &update).await.is_err());
    repo.finish_upgrade_shutdown(&job(3)).await.unwrap();
    let restored = repo.published_grain("grain").await.unwrap();
    assert_eq!(restored.package, "installed");
    assert_eq!(restored.generation, 3);
    apply(db, "dev-a", &mount("dev-a", "app", "again"))
        .await
        .unwrap();
    apply(db, "dev-z", &mount("dev-z", "app", "shadow"))
        .await
        .unwrap();
    apply(db, "", &Change::Clear).await.unwrap();
    apply(db, "", &Change::Clear).await.unwrap();
    assert!(repo.upgrade_pending(&job(5)).await.unwrap());
    repo.finish_upgrade_shutdown(&job(5)).await.unwrap();
    assert_eq!(
        repo.published_grain("grain").await.unwrap().command.argv,
        ["installed"]
    );
    assert!(repo.publisher_current("other", &other).await.unwrap());
}

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn first_mount_aborts_publication_from_an_unmounted_snapshot() {
    let (_dir, _mongod, repo) = fixture().await;
    let db = &repo.db;
    let mut publication = db.client().start_session().await.unwrap();
    publication
        .start_transaction()
        .read_concern(ReadConcern::snapshot())
        .await
        .unwrap();
    assert!(db
        .collection::<Document>("devpackages")
        .find_one(doc! {"appId":"app"})
        .session(&mut publication)
        .await
        .unwrap()
        .is_none());
    apply(db, "dev-a", &mount("dev-a", "app", "first"))
        .await
        .unwrap();
    // On a fresh database Mongo can defer a conflict on implicit collection
    // creation until commit. In both cases the stale publication must retry.
    let publication_result = async {
        fence_publication(db, &mut publication, "app").await?;
        writes::commit_once_more_if_unknown(&mut publication).await
    }
    .await;
    assert!(matches!(
        publication_result,
        Err(Error::Storage(failure)) if failure.kind == super::super::error::StorageFailureKind::TransactionAborted
    ));
}
