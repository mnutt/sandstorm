use super::initial_smtp;
use crate::repository::{test_replica::fixture, Repository, StandaloneSchema};
use mongodb::{
    bson::{doc, Document},
    Database,
};
use std::collections::BTreeMap;

#[test]
fn malformed_initial_mail_url_leaves_smtp_unconfigured() {
    let expected = doc! {"hostname":"","port":25,"returnAddress":"no-reply@site.test"};
    for url in [
        "not a URL",
        "smtp://user:%FF@relay.test",
        "https://relay.test",
    ] {
        assert_eq!(initial_smtp("site.test", Some(url)), expected);
    }
    let valid = initial_smtp("site.test", Some("smtp://usr:pw@relay.test:2525"));
    assert_eq!(valid.get_str("hostname").unwrap(), "relay.test");
    assert_eq!(valid.get_i32("port").unwrap(), 2525);
    assert!(!valid.get_bool("secure").unwrap());
    let implicit = initial_smtp("site.test", Some("smtps://localhost:2465"));
    assert_eq!(implicit.get_str("hostname").unwrap(), "localhost");
    assert_eq!(implicit.get_i32("port").unwrap(), 2465);
    assert!(implicit.get_bool("secure").unwrap());
    assert_eq!(
        valid.get_document("auth").unwrap(),
        &doc! {"user":"usr","pass":"pw"}
    );
}

async fn catalog(db: &Database) -> BTreeMap<String, Vec<mongodb::bson::Bson>> {
    let mut catalog = BTreeMap::new();
    for name in db.list_collection_names().await.unwrap() {
        let result = db.run_command(doc! {"listIndexes": &name}).await.unwrap();
        catalog.insert(
            name,
            result
                .get_document("cursor")
                .unwrap()
                .get_array("firstBatch")
                .unwrap()
                .clone(),
        );
    }
    catalog
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn rejected_standalone_startup_preserves_collections_and_indexes() {
    let (_dir, _mongo, repo) = fixture().await;
    let db = repo.db.client().database("unsupported");
    let hello = db.run_command(doc! {"hello":1}).await.unwrap();
    let uri = format!(
        "mongodb://{}/unsupported?replicaSet=fixture",
        hello.get_str("me").unwrap()
    );
    db.collection::<Document>("desktopNotifications")
        .insert_one(doc! {"_id":"old"})
        .await
        .unwrap();
    let markers = db.collection::<Document>("migrations");
    for version in [None, Some(41), Some(46)] {
        if let Some(version) = version {
            markers
                .update_one(
                    doc! {"_id":"migrations_applied"},
                    doc! {"$set":{"value":version}},
                )
                .upsert(true)
                .await
                .unwrap();
        }
        let before = catalog(&db).await;
        assert!(matches!(
            Repository::connect_with_schema(
                &uri,
                "https://example.org",
                "*.example.org",
                false,
                false,
                Some(StandaloneSchema {
                    testing: false,
                    dev_accounts: false
                })
            )
            .await,
            Err(crate::repository::Error::Invalid(_))
        ));
        assert_eq!(catalog(&db).await, before);
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn standalone_oidc_index_upgrade() {
    let (_dir, _mongo, repo) = fixture().await;
    let users = repo.db.collection::<Document>("users");
    const NAME: &str = "services.oidc.id_1";
    let index = || async {
        let indexes = catalog(&repo.db).await;
        indexes["users"]
            .iter()
            .filter_map(|i| i.as_document())
            .find(|i| i.get_str("name").ok() == Some(NAME))
            .unwrap()
            .clone()
    };
    repo.initialize_schema(true, false).await.unwrap();
    let fresh = index().await;
    assert_eq!(
        fresh.get_document("key").unwrap(),
        &doc! {"services.oidc.id":1}
    );
    assert!(fresh.get_bool("unique").unwrap());
    assert!(fresh.get_bool("sparse").unwrap());
    users.drop_index(NAME).await.unwrap();
    users
        .create_index(super::sparse("services.oidc.id", false))
        .await
        .unwrap();
    let legacy = index().await;
    users
        .insert_many([1, 2].map(|id| doc! {"_id":id,"services":{"oidc":{"id":"same"}}}))
        .await
        .unwrap();
    assert!(matches!(
        repo.initialize_schema(true, false).await,
        Err(crate::repository::Error::Invalid(
            "Cannot migrate duplicate OIDC IDs."
        ))
    ));
    assert_eq!(index().await, legacy);
    users.delete_one(doc! {"_id":2}).await.unwrap();
    repo.initialize_schema(true, false).await.unwrap();
    assert_eq!(index().await, fresh);
    repo.initialize_schema(true, false).await.unwrap();
    assert_eq!(index().await, fresh);
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn concurrent_standalone_migrations() {
    let (_dir, _mongo, repo) = fixture().await;
    let markers = repo.db.collection::<Document>("migrations");
    markers
        .insert_many([
            doc! {"_id":"migrations_applied","value":42},
            doc! {"_id":"new_server_migrations_applied","value":false},
        ])
        .await
        .unwrap();
    // A failed read of migration state must not let startup continue.
    repo.db
        .client()
        .database("admin")
        .run_command(doc! {
            "configureFailPoint":"failCommand","mode":{"times":1},
            "data":{"failCommands":["find"],"errorCode":121}
        })
        .await
        .unwrap();
    assert!(matches!(
        repo.initialize_schema(false, false).await,
        Err(crate::repository::Error::Storage(_))
    ));

    // Each standalone instance performs idempotent migrations itself. Both
    // must see completed upgrade and new-server work before returning.
    let start = || async {
        repo.initialize_schema(false, false).await.unwrap();
        for marker in [
            doc! {"_id":"migrations_applied","value":45},
            doc! {"_id":"new_server_migrations_applied","value":true},
        ] {
            assert!(markers.find_one(marker).await.unwrap().is_some());
        }
        assert!(repo
            .find("settings", doc! {"_id":"preinstalledApps"})
            .await
            .unwrap()
            .is_some());
    };
    tokio::join!(start(), start());
    start().await;
}
