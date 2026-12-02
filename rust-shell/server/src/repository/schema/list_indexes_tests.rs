use mongodb::{
    bson::{doc, Bson, DateTime, Document},
    Database,
};

async fn seed(db: &Database) {
    for collection in ["notifications", "userActions"] {
        db.collection::<Document>(collection)
            .insert_many((0..1000).map(|i| {
                doc! {"_id":format!("row-{i}"), "userId":format!("owner-{}", i % 100),
                "timestamp":DateTime::from_millis(i / 5), "appId":format!("app-{}", i % 3)}
            }))
            .await
            .unwrap();
    }
}

fn has_stage(plan: &Bson, stage: &str) -> bool {
    match plan {
        Bson::Document(d) => {
            d.get_str("stage").ok() == Some(stage) || d.values().any(|v| has_stage(v, stage))
        }
        Bson::Array(a) => a.iter().any(|v| has_stage(v, stage)),
        _ => false,
    }
}

async fn check_plans(db: &Database, indexed: bool) {
    for (collection, filter, sort, expected_rows) in [
        (
            "notifications",
            doc! {"userId":"owner-0"},
            doc! {"timestamp":-1,"_id":1},
            10,
        ),
        (
            "userActions",
            doc! {"userId":"owner-0"},
            doc! {"appId":1,"_id":1},
            10,
        ),
        (
            "userActions",
            doc! {"userId":"owner-0","appId":"app-0"},
            doc! {"appId":1,"_id":1},
            4,
        ),
    ] {
        let result = db.run_command(doc! {
            "explain":{"aggregate":collection,"pipeline":[{"$match":filter},{"$sort":sort},{"$limit":100}],"cursor":{}},
            "verbosity":"executionStats"
        }).await.unwrap();
        let stats = result.get_document("executionStats").unwrap();
        let examined = stats.get_i32("totalDocsExamined").unwrap();
        let plan = &result.get_document("queryPlanner").unwrap()["winningPlan"];
        eprintln!(
            "{collection}: returned {expected_rows}, examined {examined}, blocking sort {}",
            has_stage(plan, "SORT")
        );
        assert_eq!(stats.get_i32("nReturned").unwrap(), expected_rows);
        if indexed {
            assert_eq!(examined, expected_rows);
            assert_eq!(stats.get_i32("totalKeysExamined").unwrap(), expected_rows);
            assert!(has_stage(plan, "IXSCAN"));
            assert!(!has_stage(plan, "SORT"));
        }
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns temporary replica sets"]
async fn standalone_account_list_query_plans() {
    for upgrade in [false, true] {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        if upgrade {
            repo.db
                .collection::<Document>("migrations")
                .insert_one(doc! {"_id":"migrations_applied","value":42})
                .await
                .unwrap();
            seed(&repo.db).await;
            check_plans(&repo.db, false).await;
        }
        repo.initialize_schema(true, false).await.unwrap();
        if !upgrade {
            seed(&repo.db).await;
        }
        check_plans(&repo.db, true).await;
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns temporary replica sets"]
async fn standalone_saml_subject_lookups_use_index_on_install_and_upgrade() {
    for upgrade in [false, true] {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        if upgrade {
            repo.db
                .collection::<Document>("migrations")
                .insert_one(doc! {"_id":"migrations_applied","value":42})
                .await
                .unwrap();
        }
        repo.initialize_schema(true, false).await.unwrap();
        let users = repo.db.collection::<Document>("users");
        users.insert_many((0..100).map(|i| doc! {"_id":i,"type":"credential","services":{"saml":{"id":format!("legacy-{i}")}}})).await.unwrap();
        for id in ["legacy-5", "scoped\0unused"] {
            let result = repo
                .db
                .run_command(doc! {
                    "explain":{"find":"users","filter":{"type":"credential","services.saml.id":id}},
                    "verbosity":"executionStats",
                })
                .await
                .unwrap();
            let stats = result.get_document("executionStats").unwrap();
            assert!(has_stage(
                &result.get_document("queryPlanner").unwrap()["winningPlan"],
                "IXSCAN"
            ));
            assert!(stats.get_i32("totalDocsExamined").unwrap() <= 1);
        }
    }
}

#[tokio::test]
#[ignore = "uses a disposable Mongo replica set"]
async fn recipient_grants_select_by_both_keys_in_creation_order() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    repo.initialize_schema(true, false).await.unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens.insert_many((0..2000).map(|i| {
        let grain = if i < 1000 { format!("other-{i}") } else { "shared".into() };
        let account = if i > 1000 { format!("other-{i}") } else { "viewer".into() };
        doc! {"grainId":grain,"owner":{"user":{"accountId":account}},"created":DateTime::from_millis(i)}
    })).await.unwrap();
    let filter = doc! {"grainId":"shared","owner.user.accountId":"viewer","objectId":{"$exists":false},"trashed":{"$exists":false}};
    let sorted =
        doc! {"find":"apiTokens","filter":filter.clone(),"sort":{"created":1,"_id":1},"limit":1};
    let mut eligible = filter;
    eligible.extend(
        doc! {"frontendRef":{"$exists":false},"revoked":{"$ne":true},"suspended":{"$ne":true}},
    );
    for find in [sorted, doc! {"find":"apiTokens","filter":eligible}] {
        let plan = repo
            .db
            .run_command(doc! {"explain":find, "verbosity":"executionStats"})
            .await
            .unwrap();
        let winning = &plan.get_document("queryPlanner").unwrap()["winningPlan"];
        let stats = plan.get_document("executionStats").unwrap();
        assert!(has_stage(winning, "IXSCAN"));
        assert!(!has_stage(winning, "SORT"));
        assert_eq!(stats.get_i32("nReturned").unwrap(), 1);
        assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 1);
        assert_eq!(stats.get_i32("totalKeysExamined").unwrap(), 1);
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn unread_bell_skips_read_history() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let notes = repo.db.collection::<Document>("notifications");
    notes
        .insert_many((0..1000).map(|id| doc! {"_id":id, "userId":"owner", "isUnread":false}))
        .await
        .unwrap();
    for unread in [false, true] {
        if unread {
            notes
                .update_one(doc! {"_id":100}, doc! {"$set":{"isUnread":true}})
                .await
                .unwrap();
        }
        let explain = repo
            .db
            .run_command(doc! {
                "explain":{"find":"notifications", "filter":{"userId":"owner","isUnread":true},
                    "projection":{"_id":1}, "limit":1}, "verbosity":"executionStats"
            })
            .await
            .unwrap();
        let stats = explain.get_document("executionStats").unwrap();
        assert_eq!(stats.get_i32("nReturned").unwrap(), i32::from(unread));
        assert_eq!(
            stats.get_i32("totalDocsExamined").unwrap(),
            i32::from(unread)
        );
        assert_eq!(
            stats.get_i32("totalKeysExamined").unwrap(),
            i32::from(unread)
        );
    }
}
