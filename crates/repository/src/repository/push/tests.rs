use super::*;
use crate::repository::GrainActivity;
use crate::sandstorm_capnp::activity_capnp::activity_event;
#[test]
fn filter_is_not_a_pin_and_disabled_pins_remember_privacy() {
    let d = doc! {"enabled":true,"scope":"grain:g","pins":[{"grain":"g","enabled":false,"preview":"private"}]};
    assert!(route(&d, "other").is_none());
    assert!(!route(&d, "g").unwrap().contains_key("grain"));
    assert_eq!(preference(&d, "g")["preview"], "private");
    assert_eq!(preference(&d, "g")["enabled"], false);
}

async fn seed(repo: &Repository) -> Vec<PushUser> {
    let db = &repo.db;
    let account = "owner";
    db.collection::<Document>("users")
        .insert_one(
            doc! {"_id":account,"type":"account","signupKey":"admin","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":DateTime::now()}]}}},
        )
        .await
        .unwrap();
    db.collection::<Document>("grains").insert_one(doc!{"_id":"pad","userId":account,"private":true,"title":"Team notes",
        "cachedViewInfo":{"eventTypes":[{"notifySubscribers":true,"verbPhrase":{"defaultText":"Updated"}}]}}).await.unwrap();
    let mut users = vec![];
    for (token, g) in [("a".repeat(64), ""), ("b".repeat(64), "pad")] {
        db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&token),"accountId":account,"loginHash":"login","expires":now()+600000}).await.unwrap();
        let u = repo.push_user(&token, &hash(account)).await.unwrap();
        let endpoint = format!("https://push.invalid/{g}");
        let sub = Subscription {
            endpoint,
            ..Default::default()
        };
        repo.push_change(&u, None, Change::Register(&sub), "en")
            .await
            .unwrap();
        let status = repo.push_status(&u, g, &sub, "en").await.unwrap();
        let rev = status["revision"].as_str();
        repo.push_change(
            &u,
            rev,
            Change::Preferences {
                grain: g,
                enabled: true,
                preview: Preview::Full,
                scope: "remaining",
            },
            "en",
        )
        .await
        .unwrap();
        assert_eq!(
            repo.push_change(&u, rev, Change::Disable, "en").await,
            Err(Error::GrantChanged)
        );
        users.push(u);
    }
    users
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn only_explicit_registration_can_transfer_a_subscription() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let users = seed(&repo).await;
    let sub = Subscription {
        endpoint: "https://push.invalid/pad".into(),
        ..Default::default()
    };
    let status = repo.push_status(&users[0], "", &sub, "en").await.unwrap();
    let rev = status["revision"].as_str();
    assert_eq!(
        repo.push_change(&users[0], Some("stale"), Change::Renew(&sub), "en")
            .await,
        Err(Error::GrantChanged)
    );
    assert_eq!(
        repo.push_change(&users[0], rev, Change::Renew(&sub), "en")
            .await,
        Err(Error::GrantChanged)
    );
    assert_eq!(
        repo.push_change(&users[0], None, Change::Register(&sub), "en")
            .await,
        Err(Error::GrantChanged)
    );
    assert_eq!(
        repo.push_status(&users[1], "pad", &sub, "en")
            .await
            .unwrap()["matches"],
        true
    );
    repo.push_change(&users[0], rev, Change::Disable, "en")
        .await
        .unwrap();
    repo.push_change(&users[0], None, Change::Register(&sub), "en")
        .await
        .unwrap();
    assert_eq!(
        repo.push_status(&users[1], "pad", &sub, "en")
            .await
            .unwrap()["registered"],
        false
    );
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn scoped_summary_drains_bursts_once_across_tabs() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    seed(&repo).await;
    let token = "b".repeat(64);
    let mut watch = repo.notification_list_watch();
    let rows = repo.db.collection::<Document>("desktopNotifications");
    let created = DateTime::now();
    rows.insert_many((0..DESKTOP_BATCH + 1).map(|i| {
        doc! {
            "userId":"owner","appActivity":{"grainId":"pad"},
            "notificationId":i.to_string(),"creationDate":created
        }
    }))
    .await
    .unwrap();
    let (total, batch) = watch
        .delivery_summary(&repo, &token, "pad", true)
        .await
        .unwrap();
    assert_eq!(total, 0);
    assert_eq!(batch.len(), DESKTOP_BATCH);
    let (_, last) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        watch.delivery_summary(&repo, &token, "pad", true),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(last.len(), 1);
    assert!(!batch.contains(&last[0]));
    // A later commit with the same timestamp must still be delivered.
    rows.insert_one(doc! {"userId":"owner","appActivity":{"grainId":"pad"},
    "notificationId":"late","creationDate":created})
        .await
        .unwrap();
    let session = hash(&token);
    let (left, right) = tokio::join!(
        repo.desktop_alerts("owner", &session, "pad"),
        repo.desktop_alerts("owner", &session, "pad")
    );
    let mut alerts = left.unwrap();
    alerts.extend(right.unwrap());
    assert_eq!(alerts, ["late"]);
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn pinned_delivery_fallback_and_revocation() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let users = seed(&repo).await;
    let db = &repo.db;
    let account = "owner";
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<activity_event::Builder>();
    event.set_path("doc");
    event
        .reborrow()
        .init_notification()
        .init_body()
        .set_default_text("Friday");
    let event = GrainActivity::read(event.into_reader(), 0).unwrap();
    for _ in 0..2 {
        repo.record_activity("pad", &event, None).await.unwrap();
    }
    let jobs = db.collection::<Document>(JOBS);
    assert_eq!(jobs.count_documents(doc! {}).await.unwrap(), 2);
    jobs.update_many(doc! {}, doc! {"$set":{"due":DateTime::now()}})
        .await
        .unwrap();
    let j = repo.claim_push().await.unwrap().unwrap();
    assert!(j.get_bool("pinned").unwrap());
    assert!(repo.claim_push().await.unwrap().is_none());
    repo.record_activity("pad", &event, None).await.unwrap();
    repo.finish_push(&j, Completion::Retry(600000))
        .await
        .unwrap();
    let next = jobs.find_one(doc! {"pinned":true}).await.unwrap().unwrap();
    assert_eq!(next.get_i32("attempts").unwrap(), 0);
    assert!(next.get_datetime("due").unwrap().timestamp_millis() < now() + 5000);
    jobs.update_many(doc! {}, doc! {"$set":{"due":DateTime::now()}})
        .await
        .unwrap();
    let j = repo.claim_push().await.unwrap().unwrap();
    let delivery = repo.push_delivery(&j).await.unwrap().unwrap();
    assert_eq!(delivery.body, "Team notes\nFriday");
    assert_eq!(delivery.badge, Some(1));
    let n = string(&j, "notification");
    assert_eq!(
        repo.push_link(&users[1], "pad", &n).await.unwrap(),
        "/grain/pad/doc"
    );
    assert!(repo.push_link(&users[1], "other", &n).await.is_err());
    assert!(repo
        .desktop_alerts(account, &users[1].session, "pad")
        .await
        .unwrap()
        .is_empty());
    let (rows, _) = repo
        .notification_list_watch()
        .notifications(&repo, &"b".repeat(64), 0, true, "pad", "en")
        .await
        .unwrap();
    assert_eq!(rows[0].preview, "Friday");
    let status = repo
        .push_status(&users[1], "pad", &Subscription::default(), "en")
        .await
        .unwrap();
    repo.push_change(
        &users[1],
        status["revision"].as_str(),
        Change::Preferences {
            grain: "pad",
            enabled: true,
            preview: Preview::Private,
            scope: "remaining",
        },
        "en",
    )
    .await
    .unwrap();
    assert!(repo.push_delivery(&j).await.unwrap().unwrap().private);
    let mut stale = j.clone();
    stale.insert("lease", "expired");
    repo.finish_push(&stale, Completion::ReleaseFallback)
        .await
        .unwrap();
    assert!(repo.claim_push().await.unwrap().is_none());
    repo.finish_push(&j, Completion::ReleaseFallback)
        .await
        .unwrap();
    let shell = repo.claim_push().await.unwrap().unwrap();
    assert!(!shell.get_bool("pinned").unwrap());
    db.collection::<Document>("grains")
        .delete_one(doc! {"_id":"pad"})
        .await
        .unwrap();
    assert!(repo.push_delivery(&shell).await.unwrap().is_none());
    assert!(repo.push_link(&users[0], "", &n).await.is_err());
}
