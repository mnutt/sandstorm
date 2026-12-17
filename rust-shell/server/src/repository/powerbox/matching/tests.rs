use super::*;
use crate::repository::{hash, test_replica};
use mongodb::bson::DateTime;
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn grain_pages_batch_package_reads_and_resume_in_recent_order() {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let login = "a".repeat(64);
    let now = DateTime::now();
    repo.db
        .collection::<Document>("users")
        .insert_one(doc! {
            "_id":"owner", "type":"account", "loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"source","when":now}]}}
        })
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .insert_one(doc! {
            "_id":hash(&login), "accountId":"owner", "loginHash":"source",
            "expires":now.timestamp_millis()+3_600_000
        })
        .await
        .unwrap();
    repo.db
        .collection::<Document>("packages")
        .insert_one(doc! {
            "_id":"package", "appId":"app", "manifest":{"appTitle":{"defaultText":"Notes"}}
        })
        .await
        .unwrap();
    let mut ids: Vec<_> = (0..PAGE * 2 + 3)
        .map(|i| format!("provider-{i:03}"))
        .collect();
    repo.db
        .collection::<Document>("grains")
        .insert_many(ids.iter().rev().map(|id| {
            doc! {
                "_id":id, "title":id, "userId":"owner", "packageId":"package", "private":true,
                "identityId":"11".repeat(32)
            }
        }))
        .await
        .unwrap();
    // Exercise both the timestamp tie breaker and the transition to missing dates.
    repo.db
        .collection::<Document>("grains")
        .update_many(
            doc! {"_id":{"$in":&ids[30..]}},
            doc! {"$set":{"lastUsed":now}},
        )
        .await
        .unwrap();
    ids.rotate_left(30);
    let lease = repo
        .issue_account_session(&login, &ids[0], "https://example.org")
        .await
        .unwrap();
    let chain = [lease.lease];
    let clauses = Arc::new(vec![Clause {
        tags: vec![descriptor::Tag {
            id: ui_view::Client::TYPE_ID.to_string(),
            value: None,
        }],
        quality: super::super::Quality::Acceptable,
    }]);
    let mut cursor = CandidateCursor::default();
    let mut seen = Vec::new();
    let cancel = Arc::new(AtomicBool::new(false));
    repo.db.run_command(doc! {"profile":2}).await.unwrap();
    for page in 0..3 {
        let start = Instant::now();
        let (matches, next) = repo
            .powerbox_page(&login, &chain, clauses.clone(), &cursor, cancel.clone())
            .await
            .unwrap();
        let elapsed = start.elapsed();
        let count = if page < 2 { PAGE } else { 3 };
        assert_eq!(matches.cards.len(), count);
        for (id, card) in matches.cards {
            assert!(matches.view_revisions.contains_key(&id));
            assert!(card.ui_view);
            assert_eq!(card.app_title, "Notes");
            seen.push(id);
        }
        assert_eq!(next.has_more(), page < 2);
        cursor = next;
        if page == 0 {
            // Exclude profiler inspection itself and make the idle interval observable.
            let profile = repo.db.collection::<Document>("system.profile");
            let filter = doc! {"command.find":{"$exists":true,"$ne":"system.profile"}};
            let reads: Vec<Document> = profile
                .find(filter.clone())
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            let owned = reads
                .iter()
                .find(|row| {
                    at(row, "command.filter.userId").and_then(Bson::as_str) == Some("owner")
                        && at(row, "command.sort._id").is_some()
                })
                .expect("owned provider query");
            assert_eq!(
                at(owned, "command.limit")
                    .and_then(|v| v.as_i64().or_else(|| v.as_i32().map(i64::from))),
                Some(PAGE as i64 + 1)
            );
            assert_eq!(reads.iter().filter(|row| at(row,"command.find").and_then(Bson::as_str)==Some("packages")).count(),1);
            let idle = Instant::now();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let after = profile.count_documents(filter).await.unwrap();
            assert_eq!(after, reads.len() as u64);
            eprintln!("first provider page {elapsed:?}, {} finds, 1 package find, plan {:?}; idle {:?}, 0 additional finds",
                reads.len(),owned.get_str("planSummary"),idle.elapsed());
        }
    }
    repo.db.run_command(doc! {"profile":0}).await.unwrap();
    assert_eq!(seen, ids);
    let packages = repo
        .db
        .collection::<Document>("system.profile")
        .count_documents(doc! {"command.find":"packages"})
        .await
        .unwrap();
    assert_eq!(packages, 3, "one package lookup per page");

    // More than a page of duplicate grants for an owned grain must not hide
    // the following received grain, even when the first page has no cards.
    repo.db
        .collection::<Document>("grains")
        .update_many(doc! {"userId":"owner"}, doc! {"$set":{"lastUsed":now}})
        .await
        .unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens
        .insert_many((0..PAGE + 2).map(|i| {
            doc! {
                "_id":format!("edge-{i}"), "grainId":&ids[0], "accountId":"owner",
                "owner":{"user":{"accountId":"owner"}}
            }
        }))
        .await
        .unwrap();
    let shared = "shared-provider";
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {
            "_id":shared, "userId":"sender", "private":true, "title":"Sender title"
        })
        .await
        .unwrap();
    tokens
        .insert_one(doc! {
            "_id":"shared-edge", "grainId":shared, "accountId":"sender", "created":now,
            "roleAssignment":{"allAccess": Bson::Null},
            "owner":{"user":{"accountId":"owner","title":"Received title"}}
        })
        .await
        .unwrap();
    let received = CandidateCursor {
        first_page_read: true,
        people: Position::Done,
        grains: Position::After("zzz".into(), Some(now)),
    };
    let (empty, next) = repo
        .powerbox_page(&login, &chain, clauses.clone(), &received, cancel.clone())
        .await
        .unwrap();
    assert!(empty.cards.is_empty() && next.has_more());
    let (last, done) = repo
        .powerbox_page(&login, &chain, clauses.clone(), &next, cancel.clone())
        .await
        .unwrap();
    assert_eq!(last.cards.len(), 1);
    assert_eq!(last.cards[0].0, shared);
    assert!(!done.has_more());

    tokens
        .update_one(
            doc! {"_id":"shared-edge"},
            doc! {"$set":{"lastUsed":DateTime::from_millis(now.timestamp_millis()+1000)}},
        )
        .await
        .unwrap();
    let (recent, _) = repo
        .powerbox_page(
            &login,
            &chain,
            clauses.clone(),
            &CandidateCursor::default(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(recent.cards[0].0, shared);
    assert_eq!(recent.cards[0].1.title, "Received title");

    // A cursor cannot outlive its original requesting grain lease.
    repo.db
        .collection::<Document>("sessions")
        .delete_one(doc! {"_id": &chain[0]})
        .await
        .unwrap();
    assert!(matches!(
        repo.powerbox_page(&login, &chain, clauses, &next, cancel)
            .await,
        Err(Error::GrainUnavailable)
    ));
}
