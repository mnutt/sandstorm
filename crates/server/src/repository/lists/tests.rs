use super::*;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn grain_sizes_are_optional_and_owner_only() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    repo.db
        .collection::<Document>("grains")
        .insert_many([
            doc! {"_id":"empty","userId":"owner","size":0},
            doc! {"_id":"large","userId":"owner","size":5_000_000_000_i64},
            doc! {"_id":"legacy","userId":"owner","size":1234.0},
            doc! {"_id":"unknown","userId":"owner"},
        ])
        .await
        .unwrap();
    repo.db
        .collection::<Document>("apiTokens")
        .insert_one(doc! {"_id":"share","grainId":"large","owner":{"user":{
            "accountId":"guest","title":"Shared","denormalizedGrainMetadata":{}
        }}})
        .await
        .unwrap();
    let (rows, _) = repo
        .grains("owner", 0, Some(&GrainQuery::default()))
        .await
        .unwrap();
    let size = |key: &str| rows.iter().find(|row| row.key == key).unwrap().size;
    assert_eq!(size("empty"), Some(0));
    assert_eq!(size("large"), Some(5_000_000_000));
    assert_eq!(size("legacy"), Some(1234));
    assert_eq!(size("unknown"), None);
    let (shared, _) = repo.grains("guest", 0, None).await.unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].size, None);
}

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
    let session_icons = async || {
        let mut tx = repo.db.client().start_session().await.unwrap();
        let pkg = repo
            .grain_session_package(&mut tx, "app", "p")
            .await
            .unwrap();
        (
            repo.package_icon(pkg.as_ref(), false),
            repo.pin_icon(pkg.as_ref()),
        )
    };
    let (before, small) = read_page().await;
    assert_eq!(
        session_icons().await,
        (
            "/image-assets/grain-icon".into(),
            "/image-assets/grid-icon".into()
        )
    );
    packages
        .update_one(
            doc! {"_id":"p"},
            doc! {"$set":{"manifest.metadata.icons.appGrid.assetId2xDpi":"grid-2x"}},
        )
        .await
        .unwrap();
    assert_eq!(session_icons().await.1, "/image-assets/grid-2x");
    packages
        .update_one(
            doc! {"_id":"p"},
            doc! {"$unset":{"manifest.metadata.icons.appGrid.assetId2xDpi":1}},
        )
        .await
        .unwrap();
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
    let mounts = repo.db.collection::<Document>("devpackages");
    mounts
        .insert_one(doc! {"_id":"mount","appId":"app","manifest":{
            "metadata":{"icons":{"appGrid":{"assetId":"mounted-icon"}}}
        }})
        .await
        .unwrap();
    let displayed = async || {
        let rows = repo.grains("owner", 0, None).await.unwrap().0;
        let (icon, _) = session_icons().await;
        assert!(rows.iter().all(|r| r.icon_src == icon));
        icon
    };
    assert_eq!(displayed().await, "/image-assets/mounted-icon");
    packages.delete_one(doc! {"_id":"p"}).await.unwrap();
    mounts
        .update_one(
            doc! {"_id":"mount"},
            doc! {"$unset":{"manifest.metadata.icons":1}},
        )
        .await
        .unwrap();
    assert_eq!(displayed().await, repo.icon("app", None, false));
    mounts.delete_many(doc! {}).await.unwrap();
    let (rows, _) = repo.grains("owner", 0, None).await.unwrap();
    assert_eq!(rows.len(), 100);
    assert!(rows
        .iter()
        .all(|r| r.icon_src.is_empty() && r.app_title.is_empty()));
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn dev_actions_override_installed_and_bind_manifest_revision_through_publication() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let login = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    let mounts = repo.db.collection::<Document>("devpackages");
    let actions = repo.db.collection::<Document>("userActions");
    let installed = doc! {"_id":"action","appId":"app","userId":&owner,"packageId":"pkg",
    "command":{"argv":["bin/installed"]}};
    repo.db
        .collection::<Document>("packages")
        .insert_one(doc! {"_id":"pkg","appId":"app",
        "status":"ready","manifest":{"appVersion":2}})
        .await
        .unwrap();
    actions.insert_one(installed).await.unwrap();
    let installed_plan = repo
        .reserve_grain_creation(&login, "action", "installed")
        .await
        .unwrap();

    let mount = doc! {"_id":"mount","appId":"app","mountProc":true,
    "rustMountId":mongodb::bson::oid::ObjectId::new(),
    "manifest":{"appVersion":3,"appTitle":{"defaultText":"Live app"},
    "metadata":{"shortDescription":{"defaultText":"Mounted"},"icons":{"appGrid":{"assetId":"live-icon"}}},
    "actions":[{"title":{"defaultText":"Needs input"},"input":{"capability":{}}},
        {"title":{"defaultText":"Live action"},"input":{"none":null},"command":{"argv":["bin/live"]}}]}};
    mounts.insert_one(&mount).await.unwrap();
    let mut secondary = mount.clone();
    secondary.insert("_id", "second");
    mounts.insert_one(secondary).await.unwrap();
    assert!(repo
        .publish_grain_creation(&login, "action", "Stale", &installed_plan)
        .await
        .is_err());
    let list = repo.apps(&owner, Some(0), "").await.unwrap();
    assert_eq!(list.actions.len(), 1);
    let action = &list.actions[0];
    assert!(action.development);
    assert_eq!(action.app_title, "Live app");
    assert_eq!(action.title, "Live action");
    assert_eq!(action.short_description, "Mounted");
    assert_eq!(action.icon_src, "/image-assets/live-icon");
    assert!(repo
        .reserve_grain_creation(&login, "action", "hidden")
        .await
        .is_err());
    let plan = repo
        .reserve_grain_creation(&login, &action.key, "first")
        .await
        .unwrap();
    assert!(plan.start.dev && plan.start.mount_proc);
    assert_eq!(plan.start.package, "mount");
    assert_eq!(plan.start.command.argv, ["bin/live"]);

    mounts
        .update_one(doc! {"_id":"mount"}, doc! {"$inc":{"rustViewRevision":1}})
        .await
        .unwrap();
    assert!(repo
        .publish_grain_creation(&login, &action.key, "Stale", &plan)
        .await
        .is_err());
    assert!(repo
        .reserve_grain_creation(&login, &action.key, "stale")
        .await
        .is_err());
    mounts
        .update_one(
            doc! {"_id":"mount"},
            doc! {"$set":{
                "manifest.actions":[{"input":{"capability":{}}}]
            }},
        )
        .await
        .unwrap();
    actions
        .insert_one(
            doc! {"_id":"ordinary-action","userId":&owner,"appId":"ordinary",
            "appTitle":{"defaultText":"Alphabetically first"}},
        )
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .insert_many(["app", "ordinary"].map(|id| doc! {"appId":id,"userId":&owner}))
        .await
        .unwrap();
    let catalog = repo.app_catalog(&login, 0, "").await.unwrap();
    assert_eq!(catalog.most_used.len(), 1);
    assert_eq!(catalog.most_used[0].app_id, "ordinary");
    assert_eq!(catalog.page.actions.len(), 2);
    assert_eq!(catalog.page.actions[0].app_id, "app");
    actions
        .delete_one(doc! {"_id":"ordinary-action"})
        .await
        .unwrap();
    assert!(catalog.page.actions[0].development);
    assert!(catalog.page.actions[0].key.is_empty());
    mounts.delete_many(doc! {}).await.unwrap();
    let restored = repo.app_catalog(&login, 0, "").await.unwrap();
    assert_eq!(restored.most_used.len(), 1);
    assert_eq!(restored.most_used[0].app_id, "app");
    assert!(!restored.most_used[0].development);
    assert_eq!(
        repo.apps(&owner, Some(0), "app").await.unwrap().actions[0].key,
        "action"
    );

    actions.delete_one(doc! {"_id":"action"}).await.unwrap();
    let mut remounted = mount;
    remounted.insert("rustMountId", mongodb::bson::oid::ObjectId::new());
    mounts.insert_one(remounted).await.unwrap();
    let list = repo.apps(&owner, None, "app").await.unwrap();
    assert_eq!(list.actions.len(), 1);
    let fresh = &list.actions[0].key;
    assert_ne!(*fresh, action.key);
    let plan = repo
        .reserve_grain_creation(&login, fresh, "dev-only")
        .await
        .unwrap();
    repo.publish_grain_creation(&login, fresh, "Dev only", &plan)
        .await
        .unwrap();
    let grain = repo
        .find("grains", doc! {"_id":"dev-only"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grain.get_str("packageId").unwrap(), "mount");
    assert_eq!(grain.get_i64("appVersion").unwrap(), 3);
    assert_eq!(grain.get_str("userId").unwrap(), owner);
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn app_catalog_pages_apps_and_ranks_usage_across_pages() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let token = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&token).await.unwrap().account_id;
    let actions = repo.db.collection::<Document>("userActions");
    actions
        .insert_many((0..101).map(|i| {
            let id = format!("app-{i:03}");
            doc! {"_id":&id,"userId":&owner,"appId":&id,"appTitle":{"defaultText":&id}}
        }))
        .await
        .unwrap();
    actions.insert_one(doc! {"_id":"extra","userId":&owner,"appId":"app-099","appTitle":{"defaultText":"app-099"}}).await.unwrap();
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":"used","appId":"app-100","userId":&owner})
        .await
        .unwrap();
    let first = repo.app_catalog(&token, 0, "").await.unwrap();
    assert_eq!(first.total, 101);
    assert_eq!(first.page.actions.len(), 100);
    assert!(first.page.limited);
    assert_eq!(first.most_used[0].app_id, "app-100");
    let last = repo.app_catalog(&token, 1, "").await.unwrap();
    assert_eq!(last.page.actions.len(), 1);
    assert_eq!(last.page.actions[0].app_id, "app-100");
    assert!(!last.page.limited);
    let filtered = repo.app_catalog(&token, 0, "APP-100").await.unwrap();
    assert_eq!(filtered.page.actions, last.page.actions);
    assert_eq!(
        repo.list_apps(&token, 0, "app-099")
            .await
            .unwrap()
            .actions
            .len(),
        2
    );
}
