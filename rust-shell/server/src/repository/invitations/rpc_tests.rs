use crate::{
    repository::{
        test_rpc::{self, outcome},
        Repository,
    },
    shell_capnp::{account, DirectAccess, FailureCode},
};
use mongodb::bson::{doc, Document};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn invitation_authority_and_legacy_metadata() {
    test_rpc::run(check_invitations).await;
}

async fn change_access(
    admin: &account::Client,
    id: &str,
    expected: DirectAccess,
    access: DirectAccess,
) -> capnp::Result<()> {
    let mut request = admin.set_user_access_request();
    let mut input = request.get();
    input.set_id(id);
    input.set_expected(expected);
    input.set_access(access);
    let response = request.send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();
    Ok(())
}

async fn check_invitations(repo: Arc<Repository>) -> capnp::Result<()> {
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let admin = alice.shell.account_request().send().pipeline.get_account();
    let account = bob.shell.account_request().send().pipeline.get_account();
    let keys = repo.db.collection::<Document>("signupKeys");

    // Keep the same Account capability across promotion and demotion.
    change_access(
        &admin,
        &bob.id,
        DirectAccess::Member,
        DirectAccess::Administrator,
    )
    .await?;
    let response = account.create_invitation_request().send().promise.await?;
    let invitation = outcome(response.get()?.get_result()?).unwrap();
    let key = invitation
        .get_url()?
        .to_str()?
        .strip_prefix("/signup/")
        .unwrap();
    assert!(!key.is_empty());
    let row = keys.find_one(doc! {"_id":key}).await.unwrap().unwrap();
    assert!(!row.get_bool("used").unwrap());
    assert!(!row.contains_key("quota"));

    change_access(
        &admin,
        &bob.id,
        DirectAccess::Administrator,
        DirectAccess::None,
    )
    .await?;
    let denied = account.create_invitation_request().send().promise.await?;
    assert_eq!(
        outcome(denied.get()?.get_result()?).err(),
        Some(FailureCode::PermissionDenied)
    );
    let mut email = account.email_invitation_request();
    email.get().set_recipient("invitee@example.test");
    email.get().set_subject("Join this Sandstorm");
    email.get().set_message("Click $KEY to join.");
    let denied = email.send().promise.await?;
    assert_eq!(
        outcome(denied.get()?.get_result()?).err(),
        Some(FailureCode::PermissionDenied)
    );
    assert_eq!(keys.count_documents(doc! {}).await.unwrap(), 1);

    // An existing Meteor email invitation can carry both a plan and a numeric quota.
    keys.insert_one(
        doc! {"_id":"legacy-invite", "used":false, "definitelySent":true,
        "email":"invitee@example.test", "note":"E-mail invite to invitee@example.test",
        "quota":4321, "plan":"team"},
    )
    .await
    .unwrap();
    let mut accept = account.accept_invitation_request();
    accept.get().set_key("legacy-invite");
    let response = accept.send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();
    let user = repo
        .db
        .collection::<Document>("users")
        .find_one(doc! {"_id":&bob.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.get_str("signupKey").unwrap(), "legacy-invite");
    assert_eq!(user.get_str("signupEmail").unwrap(), "invitee@example.test");
    assert_eq!(
        user.get_str("signupNote").unwrap(),
        "E-mail invite to invitee@example.test"
    );
    assert_eq!(user.get_i32("quota").unwrap(), 4321);
    assert_eq!(user.get_str("plan").unwrap(), "team");
    let used = keys
        .find_one(doc! {"_id":"legacy-invite"})
        .await
        .unwrap()
        .unwrap();
    assert!(used.get_bool("used").unwrap());
    Ok(())
}
