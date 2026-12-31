use super::*;
use mongodb::bson::DateTime;
use tokio::time::timeout;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn scoped_list_watches_only_read_their_projection() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let db = &repo.db;
    let token = "a".repeat(64);
    let now = DateTime::now();
    let linked = db.collection::<Document>("rustShellLinkedSessions");
    linked
        .insert_one(
            doc! {"_id":hash(&token), "accountId":"owner", "loginHash":"login",
            "expires":now.timestamp_millis() + 600_000},
        )
        .await
        .unwrap();
    db.collection::<Document>("users")
        .insert_one(
            doc! {"_id":"owner", "profile":{"name":"Alice"}, "loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
        )
        .await
        .unwrap();
    db.collection::<Document>("grains")
        .insert_one(doc! {"_id":"g","userId":"owner","title":"needle"})
        .await
        .unwrap();
    // A TLS update is an ordered barrier for all preceding seed events.
    let mut tls = repo.tls_changes.subscribe();
    timeout(Duration::from_secs(10), async {
        while !tls.borrow_and_update().ready {
            tls.changed().await.unwrap();
        }
        db.collection::<Document>("settings")
            .insert_one(doc! {"_id":"tlsKeys"})
            .await
            .unwrap();
        tls.changed().await.unwrap();
    })
    .await
    .unwrap();

    db.run_command(doc! {"profile":2, "filter":{"$or":[
        {"command.aggregate":{"$in":["grains","notifications","userActions"]}},
        {"command.find":{"$in":["users","rustShellLinkedSessions","notifications"]}}
    ]}})
    .await
    .unwrap();
    let profile = db.collection::<Document>("system.profile");
    let count = async |field: &str, collection: &str| {
        profile
            .count_documents(doc! {field:collection})
            .await
            .unwrap()
    };
    let mut grains = repo.grain_list_watch();
    let mut notices = repo.notification_list_watch();
    let query = GrainQuery {
        search: "needle".into(),
        ..Default::default()
    };
    let (rows, more) = grains.grains(&repo, &token, 0, &query).await.unwrap();
    assert!(!more);
    assert_eq!(rows[0].key, "g");
    assert_eq!(count("command.aggregate", "grains").await, 1);
    assert_eq!(count("command.aggregate", "notifications").await, 0);
    assert_eq!(count("command.aggregate", "userActions").await, 0);

    assert_eq!(
        notices
            .notifications(&repo, &token, 0, false, "", "en")
            .await
            .unwrap(),
        (vec![], 0)
    );
    let notes = db.collection::<Document>("notifications");
    notes
        .insert_one(doc! {"_id":"n","userId":"owner","text":{"defaultText":"first"}})
        .await
        .unwrap();
    let (rows, total) = timeout(
        Duration::from_secs(5),
        notices.notifications(&repo, &token, 0, false, "", "en"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows[0].body, "first");
    assert!(!grains.changes.has_changed().unwrap());
    assert_eq!(count("command.aggregate", "grains").await, 1);
    assert_eq!(count("command.aggregate", "userActions").await, 0);
    assert_eq!(
        count("command.find", "notifications").await,
        0,
        "no unread badge lookup"
    );

    let reads = count("command.find", "users").await;
    assert!(timeout(
        Duration::from_millis(1150),
        grains.grains(&repo, &token, 0, &query)
    )
    .await
    .is_err());
    assert_eq!(
        count("command.find", "users").await,
        reads,
        "idle watch re-read authority"
    );
    assert_eq!(count("command.aggregate", "grains").await, 1);

    notes
        .update_one(
            doc! {"_id":"n"},
            doc! {"$set":{"text.defaultText":"updated"}},
        )
        .await
        .unwrap();
    let (rows, total) = timeout(
        Duration::from_secs(5),
        notices.notifications(&repo, &token, 0, false, "", "en"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows[0].body, "updated");
    assert!(!grains.changes.has_changed().unwrap());

    // The browser root watches the badge while its page independently hydrates rows.
    let mut browser = repo.root_watch();
    let aggregates_before = count("command.aggregate", "notifications").await;
    let initial = browser.root_snapshot(&repo, &token, None).await.unwrap();
    assert!(initial.entries.is_empty());
    assert!(!initial.has_unread);
    assert_eq!(
        count("command.aggregate", "notifications").await,
        aggregates_before
    );
    let grain_reads = count("command.aggregate", "grains").await;
    let catalog_reads = count("command.aggregate", "userActions").await;
    // Changing the shell title should reuse both cached lists.
    db.collection::<Document>("settings")
        .insert_one(doc! {"_id":"serverTitle","value":"Research Lab"})
        .await
        .unwrap();
    let configured = timeout(
        Duration::from_secs(5),
        browser.root_snapshot(&repo, &token, Some(&initial.version)),
    )
    .await
    .unwrap()
    .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&configured.configuration).unwrap();
    assert_eq!(settings["serverTitle"], "Research Lab");
    notes
        .insert_one(doc! {"_id":"badge","userId":"owner","isUnread":true})
        .await
        .unwrap();
    let (badge, page) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            browser.root_snapshot(&repo, &token, Some(&configured.version)),
            notices.notifications(&repo, &token, 0, false, "", "en"),
        )
    })
    .await
    .unwrap();
    let badge = badge.unwrap();
    assert!(badge.has_unread);
    assert!(page
        .unwrap()
        .0
        .iter()
        .any(|row| row.key == "badge" && row.unread));
    assert_eq!(count("command.aggregate", "grains").await, grain_reads);
    assert_eq!(
        count("command.aggregate", "userActions").await,
        catalog_reads
    );
    assert_eq!(
        count("command.aggregate", "notifications").await,
        aggregates_before + 2,
        "page rows and total only"
    );

    // Deletes have no recipient, so even a broad bell invalidation must reuse the menu.
    notes.delete_one(doc! {"_id":"badge"}).await.unwrap();
    let cleared = timeout(
        Duration::from_secs(5),
        browser.root_snapshot(&repo, &token, Some(&badge.version)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!cleared.has_unread);
    assert_eq!(count("command.aggregate", "grains").await, grain_reads);
    assert_eq!(
        count("command.aggregate", "userActions").await,
        catalog_reads
    );
    db.collection::<Document>("grains")
        .update_one(doc! {"_id":"g"}, doc! {"$set":{"title":"new needle"}})
        .await
        .unwrap();
    let renamed = timeout(
        Duration::from_secs(5),
        browser.root_snapshot(&repo, &token, Some(&cleared.version)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(renamed.grains[0].title, "new needle");
    // Consume the rename and deletion wakes on both page cursors before
    // isolating the linked-session update and expiry below.
    let (grain_page, notice_page) = tokio::join!(
        grains.grains(&repo, &token, 0, &query),
        notices.notifications(&repo, &token, 0, false, "", "en"),
    );
    assert_eq!(grain_page.unwrap().0[0].title, "new needle");
    assert_eq!(notice_page.unwrap().1, 1);

    // A linked-session change wakes both projections. Expiry must then
    // terminate the idle streams even without a database event at expiry.
    linked
        .update_one(
            doc! {"_id":hash(&token)},
            doc! {"$set":{"expires": DateTime::now().timestamp_millis() + 1500}},
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        let (g, n) = tokio::join!(
            grains.grains(&repo, &token, 0, &query),
            notices.notifications(&repo, &token, 0, false, "", "en")
        );
        g.unwrap();
        n.unwrap();
        let (g, n) = tokio::join!(
            grains.grains(&repo, &token, 0, &query),
            notices.notifications(&repo, &token, 0, false, "", "en")
        );
        assert_eq!(g.unwrap_err(), Error::Unauthorized);
        assert_eq!(n.unwrap_err(), Error::Unauthorized);
    })
    .await
    .unwrap();

    // Renew the linked credential, then revoke the source login while a
    // scoped watch is waiting on its new, still distant deadline.
    linked
        .update_one(
            doc! {"_id":hash(&token)},
            doc! {"$set":{"expires": now.timestamp_millis() + 600_000}},
        )
        .await
        .unwrap();
    let session =
        crate::repository::tests::session_without_bridge(repo.clone(), &token, "Alice").await;
    tokio::task::LocalSet::new()
        .run_until(timeout(
            Duration::from_secs(10),
            verify_notification_callbacks(session, db),
        ))
        .await
        .unwrap();
}

#[derive(Debug, PartialEq)]
enum NoticeUpdate {
    Page {
        revision: u64,
        reset: bool,
        body: String,
    },
    Failure(crate::shell_capnp::FailureCode),
}

async fn verify_notification_callbacks(session: crate::session::Session, db: &mongodb::Database) {
    use crate::shell_capnp::{notification_observer, result, FailureCode};
    use std::rc::Rc;
    use tokio::sync::mpsc;

    struct Observer(mpsc::UnboundedSender<NoticeUpdate>);
    impl notification_observer::Server for Observer {
        async fn update(
            self: Rc<Self>,
            params: notification_observer::UpdateParams,
            _: notification_observer::UpdateResults,
        ) -> capnp::Result<()> {
            let update = match params.get()?.get_result()?.which()? {
                result::Value(value) => {
                    let page = value?;
                    let delta = page.get_delta()?;
                    let rows = page.get_upserts()?;
                    assert_eq!(rows.len(), 1);
                    NoticeUpdate::Page {
                        revision: delta.get_revision(),
                        reset: delta.get_reset(),
                        body: rows.get(0).get_body()?.to_str()?.into(),
                    }
                }
                result::Failure(error) => NoticeUpdate::Failure(error?.get_code()?),
                result::Unset(()) => panic!("missing result"),
            };
            self.0.send(update).unwrap();
            Ok(())
        }
    }

    let shell = crate::repository::test_rpc::client(session);
    let (send, mut updates) = mpsc::unbounded_channel();
    let mut request = shell.watch_notifications_request();
    request
        .get()
        .set_observer(capnp_rpc::new_client(Observer(send)));
    let _subscription = request
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_subscription()
        .unwrap();
    assert_eq!(
        updates.recv().await.unwrap(),
        NoticeUpdate::Page {
            revision: 1,
            reset: true,
            body: "updated".into()
        }
    );
    let notes = db.collection::<Document>("notifications");
    notes
        .insert_one(doc! {"_id":"other","userId":"other-account"})
        .await
        .unwrap();
    notes
        .update_one(doc! {"_id":"n"}, doc! {"$set":{"text.defaultText":"next"}})
        .await
        .unwrap();
    assert_eq!(
        updates.recv().await.unwrap(),
        NoticeUpdate::Page {
            revision: 2,
            reset: false,
            body: "next".into()
        }
    );
    db.collection::<Document>("users")
        .update_one(
            doc! {"_id":"owner"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert_eq!(
        updates.recv().await.unwrap(),
        NoticeUpdate::Failure(FailureCode::SignInRequired)
    );
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn unread_notifications_are_filtered_before_paging_and_counting() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let mut notes = (0..100)
        .map(
            |i| doc! {"_id":format!("read-{i}"), "userId":"alice", "timestamp":2, "isUnread":false},
        )
        .collect::<Vec<_>>();
    notes.push(
        doc! {"_id":"old", "userId":"alice", "grainId":"pad", "timestamp":1, "isUnread":true},
    );
    notes.push(doc! {"_id":"other", "userId":"bob", "timestamp":3, "isUnread":true});
    repo.db
        .collection::<Document>("notifications")
        .insert_many(notes)
        .await
        .unwrap();
    let mut session = repo.notification_snapshot().await.unwrap();
    let (rows, total) = repo
        .notification_page("alice", 0, true, "", "en", &mut session)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "old");
    let (rows, total) = repo
        .notification_page("alice", 0, false, "pad", "en", &mut session)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "old");
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn notification_rows_and_count_survive_deletion_at_the_same_snapshot() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let notes = repo.db.collection::<Document>("notifications");
    let grains = repo.db.collection::<Document>("grains");
    grains
        .insert_one(doc! {"_id":"g","userId":"alice","title":"original"})
        .await
        .unwrap();
    notes
        .insert_one(doc! {"_id":"old","userId":"alice","grainId":"g","isUnread":true})
        .await
        .unwrap();
    let mut session = repo.notification_snapshot().await.unwrap();
    notes
        .find_one(doc! {"_id":"old"})
        .session(&mut session)
        .await
        .unwrap()
        .unwrap();
    let mut tx = repo.db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    notes
        .delete_one(doc! {"_id":"old"})
        .session(&mut tx)
        .await
        .unwrap();
    grains
        .update_one(doc! {"_id":"g"}, doc! {"$set":{"title":"changed"}})
        .session(&mut tx)
        .await
        .unwrap();
    tx.commit_transaction().await.unwrap();
    let (rows, total) = repo
        .notification_page("alice", 0, false, "", "en", &mut session)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "old");
    assert_eq!(rows[0].title, "original");
    assert!(rows[0].unread);
    let mut fresh = repo.notification_snapshot().await.unwrap();
    assert_eq!(
        repo.notification_page("alice", 0, false, "", "en", &mut fresh)
            .await
            .unwrap(),
        (vec![], 0)
    );
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn addressed_notifications_leave_other_accounts_idle() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let db = &repo.db;
    let token = "b".repeat(64);
    let now = DateTime::now();
    let recipient_token = "c".repeat(64);
    for (cookie, account) in [(&token, "idle"), (&recipient_token, "recipient")] {
        db.collection::<Document>("rustShellLinkedSessions")
            .insert_one(doc! {
                "_id":hash(cookie),"accountId":account,"loginHash":"login",
                "expires":now.timestamp_millis()+600_000
            })
            .await
            .unwrap();
        db.collection::<Document>("users")
            .insert_one(doc! {
                "_id":account,"profile":{"name":"Idle"},"loginCredentials":[],
                "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}
            })
            .await
            .unwrap();
    }
    let mut tls = repo.tls_changes.subscribe();
    let settings = db.collection::<Document>("settings");
    let barrier = async |tls: &mut watch::Receiver<Observation>| {
        tls.wait_for(|s| s.ready).await.unwrap();
        settings
            .update_one(doc! {"_id":"tlsKeys"}, doc! {"$inc":{"barrier":1}})
            .upsert(true)
            .await
            .unwrap();
        tls.changed().await.unwrap();
    };
    timeout(Duration::from_secs(10), async {
        barrier(&mut tls).await;
        let mut root = repo.root_watch();
        let mut page = repo.notification_list_watch();
        let initial = root.root_snapshot(&repo, &token, None).await.unwrap();
        page.notifications(&repo, &token, 0, false, "", "en")
            .await
            .unwrap();
        let mut addressed = repo.account_notices.subscribe("recipient");
        db.run_command(doc! {"profile":2, "filter":{"$or":[
            {"command.find":{"$in":["users","rustShellLinkedSessions"]}},
            {"command.aggregate":{"$in":["grains","userActions","notifications"]}}
        ]}})
        .await
        .unwrap();
        let notes = db.collection::<Document>("notifications");
        notes
            .insert_one(doc! {"_id":"n","userId":"recipient","isUnread":true})
            .await
            .unwrap();
        addressed.changes.changed().await.unwrap();
        repo.mark_notification_read(&recipient_token, "n")
            .await
            .unwrap();
        addressed.changes.changed().await.unwrap();
        barrier(&mut tls).await;
        let (root_wait, page_wait) = tokio::join!(
            timeout(
                Duration::from_millis(150),
                root.root_snapshot(&repo, &token, Some(&initial.version))
            ),
            timeout(
                Duration::from_millis(150),
                page.notifications(&repo, &token, 0, false, "", "en")
            )
        );
        assert!(root_wait.is_err() && page_wait.is_err());
        let profile = db.collection::<Document>("system.profile");
        assert_eq!(
            profile
                .count_documents(doc! {"command.aggregate":{
                "$in":["grains","userActions","notifications"]}})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            profile
                .count_documents(doc! {"command.find":"rustShellLinkedSessions"})
                .await
                .unwrap(),
            0
        );
        // begin_write reads the recipient's user record once. Neither idle
        // projection should authorize or rebuild in response to the transaction.
        assert_eq!(
            profile
                .count_documents(doc! {"command.find":"users"})
                .await
                .unwrap(),
            1
        );
        let mut former_owner = repo.notification_list_watch();
        assert_eq!(
            former_owner
                .notifications(&repo, &recipient_token, 0, false, "", "en")
                .await
                .unwrap()
                .1,
            1
        );
        // A transfer must wake the old and new recipients. A delete without
        // any recipient in its event also wakes every affected projection.
        notes
            .update_one(
                doc! {"_id":"n"},
                doc! {"$set":{"userId":"idle","isUnread":true}},
            )
            .await
            .unwrap();
        let moved = root
            .root_snapshot(&repo, &token, Some(&initial.version))
            .await
            .unwrap();
        assert_eq!(
            former_owner
                .notifications(&repo, &recipient_token, 0, false, "", "en")
                .await
                .unwrap(),
            (vec![], 0)
        );
        assert!(moved.has_unread);
        assert_eq!(
            page.notifications(&repo, &token, 0, false, "", "en")
                .await
                .unwrap()
                .1,
            1
        );
        repo.dismiss_notification(&token, "n").await.unwrap();
        assert_eq!(
            page.notifications(&repo, &token, 0, false, "", "en")
                .await
                .unwrap(),
            (vec![], 0)
        );
        db.collection::<Document>("users").update_one(doc! {"_id":"idle"},
            doc! {"$inc":{"rustShellWriteRevision":1},"$set":{"services.resume.loginTokens":[]}}
        ).await.unwrap();
        assert_eq!(
            page.notifications(&repo, &token, 0, false, "", "en")
                .await
                .unwrap_err(),
            Error::Unauthorized
        );
    })
    .await
    .unwrap();
}
