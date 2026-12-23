use crate::{
    repository::{
        test_rpc::{self, outcome},
        Repository,
    },
    shell_capnp::{grain_handle, result, FailureCode, GrainDisposition},
};
use mongodb::bson::{doc, DateTime, Document};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn grain_rpc_disposition_tracks_owner_and_recipient() {
    test_rpc::run(check_dispositions).await;
}

async fn disposition(handle: &grain_handle::Client) -> capnp::Result<GrainDisposition> {
    let reply = handle.read_request().send().promise.await?;
    Ok(outcome(reply.get()?.get_result()?)
        .unwrap()
        .get_disposition()?)
}

async fn check_dispositions(repo: Arc<Repository>) -> capnp::Result<()> {
    use GrainDisposition::{Active, OwnerTrashed, Trashed, Unavailable};
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let grains = repo.db.collection::<Document>("grains");
    grains
        .insert_one(doc! {"_id":"notes","userId":&alice.id,"private":true})
        .await
        .unwrap();
    let owner = alice.grain("notes");
    let recipient = bob.grain("notes");
    assert_eq!(disposition(&alice.grain("missing")).await?, Unavailable);
    assert_eq!(disposition(&owner).await?, Active);
    assert_eq!(disposition(&recipient).await?, Unavailable);

    // Reuse the same handles across grant, trash and restore operations.
    repo.db
        .collection::<Document>("apiTokens")
        .insert_one(doc! {
            "_id":"share","grainId":"notes","accountId":&alice.id,"created":DateTime::now(),
            "owner":{"user":{"accountId":&bob.id,"title":"Shared notes"}}
        })
        .await
        .unwrap();
    assert_eq!(disposition(&recipient).await?, Active);
    let reply = owner.remove_request().send().promise.await?;
    let result::Failure(failure) = reply.get()?.get_result()?.which()? else {
        panic!("removing an active grain must fail")
    };
    let failure = failure?;
    assert_eq!(failure.get_code()?, FailureCode::Conflict);
    assert!(failure
        .get_message()?
        .to_str()?
        .contains("Move the grain to Trash"));

    let reply = owner.trash_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    assert_eq!(disposition(&owner).await?, Trashed);
    assert_eq!(disposition(&recipient).await?, OwnerTrashed);
    let reply = recipient.trash_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    assert_eq!(disposition(&recipient).await?, Trashed);
    let reply = recipient.restore_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    assert_eq!(disposition(&recipient).await?, OwnerTrashed);
    assert_eq!(disposition(&owner).await?, Trashed);

    let reply = owner.restore_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    assert_eq!(disposition(&owner).await?, Active);
    assert_eq!(disposition(&recipient).await?, Active);
    let reply = recipient.trash_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    let reply = recipient.remove_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    assert_eq!(disposition(&recipient).await?, Unavailable);
    assert_eq!(disposition(&owner).await?, Active);

    // The installed test performs permanent deletion with a live backend.
    // Here the original handle must reflect deletion by another client.
    let reply = owner.trash_request().send().promise.await?;
    outcome(reply.get()?.get_result()?).unwrap();
    let other = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap();
    assert!(repo
        .remove_grain(&other.token, "notes")
        .await
        .unwrap()
        .is_some());
    assert_eq!(disposition(&owner).await?, Unavailable);
    Ok(())
}
