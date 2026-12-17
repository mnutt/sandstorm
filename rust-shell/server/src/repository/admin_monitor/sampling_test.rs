//! Run the sampler against a disposable replica set. Exercise report selection at
//! the repository boundary so this test cannot contact the statistics collector.
use super::*;
use crate::repository::hash;
#[tokio::test]
#[ignore = "uses the bundled mongod7 and owns a temporary replica set"]
async fn samples_are_idempotent_and_follow_administrator_consent() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let collection = |name| repo.db.collection::<Document>(name);
    let samples = collection("activityStats");
    let notices = collection("notifications");
    let report_notice = doc! {"admin.type":"reportStats","userId":"admin"};
    const DAY: i64 = 86_400_000;
    let sample_day = |day| DateTime::from_millis((20_000 + day) * DAY + 10 * 3_600_000);
    // Simulate three startup samples before the first consent prompt is due.
    for day in 0_i64..3 {
        assert!(repo.record_stats(sample_day(day)).await.unwrap().is_none());
    }
    assert!(repo
        .find("settings", doc! {"_id":"reportStats"})
        .await
        .unwrap()
        .is_none());
    let cookie = "a".repeat(64);
    let now = DateTime::now();
    let recent = DateTime::from_millis(sample_day(3).timestamp_millis() - 1000);
    collection("users").insert_one(doc!{"_id":"admin","type":"account","isAdmin":true,"lastActive":recent,
        "loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"test-login","when":now}]}}}).await.unwrap();
    collection("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&cookie),"accountId":"admin","loginHash":"test-login","expires":now.timestamp_millis()+3_600_000}).await.unwrap();
    collection("grains")
        .insert_many([
            doc! {"_id":"first","userId":"admin","appId":"editor","lastUsed":recent},
            doc! {"_id":"second","userId":"admin","appId":"editor","lastUsed":recent},
            doc! {"_id":"older","userId":"another","appId":"editor","lastUsed":sample_day(1)},
        ])
        .await
        .unwrap();
    collection("apiTokens").insert_many(["first","second"].map(|grain|doc!{"grainId":grain,"lastUsed":recent,"owner":{"user":{"accountId":"reader"}}})).await.unwrap();
    collection("deleteStats")
        .insert_one(doc! {"type":"grain","lastActive":recent,"appId":"editor"})
        .await
        .unwrap();

    assert!(repo.record_stats(sample_day(3)).await.unwrap().is_none());
    let fourth = samples
        .find_one(doc! {"timestamp":sample_day(3)})
        .await
        .unwrap()
        .unwrap();
    let daily = fourth.get_document("daily").unwrap();
    assert_eq!(number(daily, "activeUsers"), 1.);
    assert_eq!(number(daily, "activeGrains"), 3.);
    let apps = app_rows(&fourth);
    assert_eq!(apps["editor"].periods[0], [1., 1., 2.]);
    assert_eq!(apps["editor"].periods[1], [2., 1., 3.]);
    assert_eq!(
        notices
            .count_documents(report_notice.clone())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repo.find("settings", doc! {"_id":"reportStats"})
            .await
            .unwrap()
            .unwrap()
            .get_str("value")
            .unwrap(),
        "unset"
    );

    repo.monitor_reporting(&cookie, true).await.unwrap();
    assert_eq!(notices.count_documents(report_notice).await.unwrap(), 0);
    // Consent granted after sampling must not publish that day's record retroactively.
    assert!(repo
        .record_stats(DateTime::from_millis(
            sample_day(3).timestamp_millis() + 1000
        ))
        .await
        .unwrap()
        .is_none());
    assert_eq!(samples.count_documents(doc! {}).await.unwrap(), 4);
    assert_eq!(
        samples
            .find_one(doc! {"timestamp":sample_day(3)})
            .await
            .unwrap()
            .unwrap(),
        fourth
    );
    let selected = repo
        .record_stats(sample_day(4))
        .await
        .unwrap()
        .expect("opt-in selects one report");
    assert_eq!(selected.get_i64("serverAge").unwrap(), 5);
    assert_eq!(selected.get_datetime("timestamp").unwrap(), &sample_day(4));
    assert!(repo.record_stats(sample_day(4)).await.unwrap().is_none());

    repo.monitor_reporting(&cookie, false).await.unwrap();
    assert!(!repo.reporting_enabled().await.unwrap());
    assert!(repo.record_stats(sample_day(5)).await.unwrap().is_none());
    assert_eq!(
        samples
            .count_documents(doc! {"timestamp":sample_day(5)})
            .await
            .unwrap(),
        1
    );
    assert_eq!(samples.count_documents(doc! {}).await.unwrap(), 6);
}
