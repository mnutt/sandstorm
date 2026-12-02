use super::*;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn background_activity_fanout_shares_proof_rows_and_skips_unlisted_readers() {
    let (_directory, _mongo, repo) = super::super::test_replica::fixture().await;
    let db = &repo.db;
    db.collection::<Document>("grains")
        .insert_one(doc! {
            "_id":"grain", "userId":"owner", "private":true,
            "cachedViewInfo":{"permissions":[{"name":"read"}],"eventTypes":[
                {"notifySubscribers":true, "requiredPermission":{"explicitList":Bson::Null}},
                {"notifySubscribers":true, "requiredPermission":{"permissionIndex":0}}
            ]}
        })
        .await
        .unwrap();
    let tokens = db.collection::<Document>("apiTokens");
    tokens
        .insert_many((0..12).map(|i| {
            doc! {
                "_id":format!("grant-{i}"), "grainId":"grain", "accountId":"owner",
                "roleAssignment":{"allAccess":Bson::Null},
                "owner":{"user":{"accountId":format!("reader-{i}"),"seenAllActivity":true}}
            }
        }))
        .await
        .unwrap();
    db.collection::<Document>("activitySubscriptions")
        .insert_many((0..12).map(|i| doc! {"accountId":format!("reader-{i}"),"grainId":"grain"}))
        .await
        .unwrap();
    db.run_command(doc!{"profile":2,"filter":{"$or":[{"command.distinct":"apiTokens"},
        {"command.find":"activitySubscriptions"},{"command.find":"grains","command.filter._id":"grain"}]}})
        .await.unwrap();
    let profile = db.collection::<Document>("system.profile");
    let mut message = capnp::message::Builder::new_default();
    let mut builder = message.init_root::<activity_event::Builder>();
    let mut explicit = GrainActivity::read(builder.reborrow_as_reader(), 0).unwrap();
    repo.record_activity("grain", &explicit, None)
        .await
        .unwrap();
    assert_eq!(
        profile
            .count_documents(doc! {"command.distinct":"apiTokens"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        profile
            .count_documents(doc! {"command.find":"activitySubscriptions"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        tokens
            .count_documents(doc! {"owner.user.seenAllActivity":true})
            .await
            .unwrap(),
        12
    );
    // A listed subscriber need not also be mentioned. The other subscribers remain read.
    explicit.add_user(
        doc! {"_id":"proof","objectType":"missing","frontendRef":{"identity":"reader-0"}},
        false,
        false,
    );
    repo.record_activity("grain", &explicit, None)
        .await
        .unwrap();
    let notes = db.collection::<Document>("notifications");
    assert_eq!(
        notes.count_documents(doc! {"eventType":0}).await.unwrap(),
        1
    );
    assert_eq!(
        notes
            .count_documents(doc! {"eventType":0, "userId":"reader-0"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        tokens
            .count_documents(doc! {"owner.user.seenAllActivity":true})
            .await
            .unwrap(),
        11
    );
    let lookups = doc! {"command.find":"grains","command.filter._id":"grain"};
    let before = profile.count_documents(lookups.clone()).await.unwrap();
    builder.set_type(1);
    let restricted = GrainActivity::read(builder.into_reader(), 0).unwrap();
    repo.record_activity("grain", &restricted, None)
        .await
        .unwrap();
    assert_eq!(
        db.collection::<Document>("notifications")
            .count_documents(doc! {"grainId":"grain","eventType":1})
            .await
            .unwrap(),
        13
    );
    // One activity schema lookup and one common grain permission projection.
    assert_eq!(profile.count_documents(lookups).await.unwrap() - before, 2);
}
