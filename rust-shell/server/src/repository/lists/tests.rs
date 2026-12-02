use super::*;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn owned_grain_list_payload_is_independent_of_package_description() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let packages = repo.db.collection::<Document>("packages");
    packages
        .insert_one(doc! {"_id":"p","appId":"app","manifest":{
            "appTitle":{"defaultText":"Package title"},
            "metadata":{"description":{"defaultText":""},"icons":{
                "grain":{"assetId":"grain-icon"},"appGrid":{"assetId":"grid-icon"}
            }}
        }})
        .await
        .unwrap();
    repo.db.collection::<Document>("grains")
        .insert_many((0..100).map(|i| {
            doc! {"_id":format!("g{i:03}"),"title":format!("Grain {i}"),"userId":"owner","packageId":"p","appId":"app"}
        }))
        .await.unwrap();
    repo.db
        .run_command(doc! {"profile":2,"filter":{"command.aggregate":"grains"}})
        .await
        .unwrap();
    let query = GrainQuery {
        search: "package title".into(),
        ..Default::default()
    };
    let read_page = async || {
        let (rows, more) = repo.grains("owner", 0, Some(&query)).await.unwrap();
        assert_eq!(rows.len(), 100);
        assert!(!more);
        assert!(rows
            .iter()
            .all(|row| row.owned && row.app_title == "Package title"));
        let profile = repo
            .db
            .collection::<Document>("system.profile")
            .find_one(doc! {"command.aggregate":"grains"})
            .sort(doc! {"$natural":-1})
            .await
            .unwrap()
            .unwrap();
        // The entire 100-row page fits in the first batch.
        assert_eq!(millis(profile.get("nreturned")), Some(100));
        (rows, millis(profile.get("responseLength")).unwrap())
    };
    let (before, small) = read_page().await;
    assert!(before
        .iter()
        .all(|r| r.icon_src == "/image-assets/grain-icon"));
    packages
        .update_one(
            doc! {"_id":"p"},
            doc! {"$set":{
                "manifest.metadata.description.defaultText":"x".repeat(64 * 1024)
            }},
        )
        .await
        .unwrap();
    let (after, large) = read_page().await;
    assert_eq!(before, after);
    eprintln!("100 owned grains, empty / 64 KiB description: {small} / {large} response bytes");
    assert_eq!(small, large);

    packages
        .update_one(
            doc! {"_id":"p"},
            doc! {"$unset":{"manifest.metadata.icons.grain":1}},
        )
        .await
        .unwrap();
    assert!(read_page()
        .await
        .0
        .iter()
        .all(|r| r.icon_src == "/image-assets/grid-icon"));
    packages
        .update_one(
            doc! {"_id":"p"},
            doc! {"$unset":{"manifest.metadata.icons":1}},
        )
        .await
        .unwrap();
    assert_eq!(
        read_page().await.0[0].icon_src,
        repo.icon("app", None, false)
    );
    packages.delete_one(doc! {"_id":"p"}).await.unwrap();
    let (rows, _) = repo.grains("owner", 0, None).await.unwrap();
    assert_eq!(rows.len(), 100);
    assert!(rows
        .iter()
        .all(|r| r.icon_src.is_empty() && r.app_title.is_empty()));
}
