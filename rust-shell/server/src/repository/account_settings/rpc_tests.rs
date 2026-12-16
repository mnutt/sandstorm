use crate::{
    repository::{
        hash,
        test_rpc::{self, outcome},
        Repository,
    },
    shell_capnp::{account_state, FailureCode},
};
use mongodb::bson::{doc, DateTime, Document};
use std::sync::Arc;

const EMAIL: &str = "native@example.test";
const CREDENTIAL: &str = "native-email";

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn credential_rpc_lifecycle() {
    test_rpc::run(check_credentials).await;
}

fn login_flag(state: account_state::Reader<'_>) -> capnp::Result<Option<bool>> {
    for row in state.get_credentials()? {
        if row.get_id()?.to_str()? == CREDENTIAL {
            assert_eq!(row.get_name()?.to_str()?, EMAIL);
            return Ok(Some(row.get_login()));
        }
    }
    Ok(None)
}

async fn check_credentials(repo: Arc<Repository>) -> capnp::Result<()> {
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let other = bob.shell.account_request().send().pipeline.get_account();
    let reply = other.read_request().send().promise.await?;
    let foreign = outcome(reply.get()?.get_result()?)
        .unwrap()
        .get_credentials()?
        .get(0)
        .get_id()?
        .to_str()?;
    let account = alice.shell.account_request().send().pipeline.get_account();
    let users = repo.db.collection::<Document>("users");
    repo.db
        .collection::<Document>("settings")
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":true}})
        .upsert(true)
        .await
        .unwrap();
    let code = "fixture-code";
    let token = doc! {
        "algorithm":"sha-256-scoped-v1", "digest":hash(code), "createdAt":DateTime::now(),
        "purpose":{"kind":"link","account":&alice.id,"allowLogin":true}
    };
    users
        .insert_one(doc! {"_id":CREDENTIAL,"type":"credential","profile":{},
        "services":{"email":{"email":EMAIL,"tokens":[token]}}})
        .await
        .unwrap();
    let verify = |code: &str| {
        let mut request = account.verify_email_request();
        request.get().set_email(EMAIL);
        request.get().set_code(code);
        request.get().set_allow_login(true);
        request.send().promise
    };
    let wrong = verify("wrong").await?;
    assert_eq!(
        outcome(wrong.get()?.get_result()?).err(),
        Some(FailureCode::PermissionDenied)
    );
    let linked = verify(code).await?;
    assert_eq!(
        login_flag(outcome(linked.get()?.get_result()?).unwrap())?,
        Some(true)
    );
    let replay = verify(code).await?;
    assert_eq!(
        outcome(replay.get()?.get_result()?).err(),
        Some(FailureCode::PermissionDenied)
    );
    assert!(users
        .find_one(doc! {"_id":CREDENTIAL,"services.email.tokens":{"$size":0}})
        .await
        .unwrap()
        .is_some());

    for allowed in [false, true, false] {
        let mut change = account.set_login_allowed_request();
        change.get().set_credential_id(CREDENTIAL);
        change.get().set_allowed(allowed);
        let response = change.send().promise.await?;
        assert_eq!(
            login_flag(outcome(response.get()?.get_result()?).unwrap())?,
            Some(allowed)
        );
    }
    let read = account.read_request().send().promise.await?;
    let state = outcome(read.get()?.get_result()?).unwrap();
    assert!(state
        .get_emails()?
        .iter()
        .any(|row| row.get_email().unwrap() == EMAIL && row.get_verified()));
    let original = state
        .get_credentials()?
        .iter()
        .find(|row| row.get_login())
        .unwrap()
        .get_id()?
        .to_str()?;
    let primary = |email: &str| {
        let mut change = account.set_primary_email_request();
        change.get().set_email(email);
        change.send().promise
    };
    let rejected = primary("foreign@example.test").await?;
    assert_eq!(
        outcome(rejected.get()?.get_result()?).err(),
        Some(FailureCode::InvalidInput)
    );
    let updated = primary(EMAIL).await?;
    assert!(outcome(updated.get()?.get_result()?)
        .unwrap()
        .get_emails()?
        .iter()
        .any(|row| row.get_email().unwrap() == EMAIL && row.get_primary()));

    let unlink = |id: &str| {
        let mut request = account.unlink_request();
        request.get().set_credential_id(id);
        request.send().promise
    };
    for (id, expected) in [
        (original, FailureCode::InvalidInput),
        (foreign, FailureCode::PermissionDenied),
    ] {
        let rejected = unlink(id).await?;
        assert_eq!(outcome(rejected.get()?.get_result()?).err(), Some(expected));
    }
    let removed = unlink(CREDENTIAL).await?;
    assert_eq!(
        login_flag(outcome(removed.get()?.get_result()?).unwrap())?,
        None
    );
    assert!(users
        .find_one(
            doc! {"_id":&alice.id,"primaryEmail":EMAIL,"loginCredentials.id":original,
            "nonloginCredentials.id":{"$ne":CREDENTIAL},"loginCredentials":{"$size":1}}
        )
        .await
        .unwrap()
        .is_some());
    Ok(())
}
