use crate::{
    repository::{
        test_rpc::{self, outcome},
        Repository,
    },
    shell_capnp::{notification_details, notification_handle, shell, FailureCode},
};
use mongodb::bson::{doc, Document};
use std::sync::Arc;

fn notice(shell: &shell::Client, key: &str) -> notification_handle::Client {
    let mut request = shell.notification_request();
    request.get().set_key(key);
    request.send().pipeline.get_notice()
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn notification_account_scope() {
    test_rpc::run(check_notifications).await;
}

async fn check_notifications(repo: Arc<Repository>) -> capnp::Result<()> {
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let notes = repo.db.collection::<Document>("notifications");
    // Exceed the 100-row notification page so markAllRead must cover unseen rows.
    let mut rows: Vec<_> = (0..100).map(|i| doc! {
        "_id":format!("activity-{i}"), "userId":&alice.id, "grainId":"grain", "isUnread":true,
    }).collect();
    rows.extend([
        doc! {"_id":"referral", "userId":&alice.id, "referral":true, "isUnread":true},
        doc! {"_id":"updates", "userId":&alice.id, "appUpdates":{"writer":{"packageId":"pkg"}}, "isUnread":true},
        doc! {"_id":"other", "userId":&bob.id, "referral":true, "isUnread":true},
    ]);
    notes.insert_many(rows).await.unwrap();
    repo.db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":&bob.id},
            doc! {"$set":{"referredBy":&alice.id,"profile.name":"Pending person"}},
        )
        .await
        .unwrap();

    let referral = notice(&alice.shell, "referral");
    let response = referral.read_request().send().promise.await?;
    let details = outcome(response.get()?.get_result()?).unwrap();
    let notification_details::Referrals(list) = details.which()? else {
        panic!("expected referral details");
    };
    let pending = list?.get_pending()?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending.get(0).get_name()?.to_str()?, "Pending person");

    let mut request = referral.set_statistics_reporting_request();
    request.get().set_enabled(true);
    let response = request.send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::InvalidInput)
    );

    // Foreign detail reads hide existence. Dismissal requires ownership,
    // while marking a foreign notice read is a harmless no-op.
    let foreign = notice(&alice.shell, "other");
    let response = foreign.read_request().send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::NotFound)
    );
    let response = foreign.dismiss_request().send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::PermissionDenied)
    );
    let response = foreign.mark_read_request().send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();
    let response = notice(&alice.shell, "")
        .mark_read_request()
        .send()
        .promise
        .await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::InvalidInput)
    );

    let count = async |user: &str, unread: bool| {
        notes
            .count_documents(doc! {"userId":user, "isUnread":unread})
            .await
            .unwrap()
    };
    assert_eq!(count(&alice.id, true).await, 102);
    let response = alice.shell.mark_all_read_request().send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();
    assert_eq!(count(&alice.id, false).await, 102);
    assert_eq!(count(&bob.id, true).await, 1);

    let response = referral.dismiss_request().send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();
    let response = referral.read_request().send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::NotFound)
    );
    let response = referral.dismiss_request().send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::NotFound)
    );
    let response = notice(&bob.shell, "other")
        .dismiss_request()
        .send()
        .promise
        .await?;
    outcome(response.get()?.get_result()?).unwrap();
    Ok(())
}
