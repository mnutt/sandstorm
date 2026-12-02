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
