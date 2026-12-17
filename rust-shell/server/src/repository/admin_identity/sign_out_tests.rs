use crate::{
    repository::{
        test_rpc::{self, outcome},
        Repository,
    },
    shell_capnp::{admin_identity::Kind, FailureCode},
};
use mongodb::bson::{doc, Document};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn provider_sign_out_scope() {
    test_rpc::run(check_scope).await;
}

async fn check_scope(repo: Arc<Repository>) -> capnp::Result<()> {
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let _second = test_rpc::login(&repo, "Bob").await;
    let carol = test_rpc::login(&repo, "Carol").await;
    let admin = alice.shell.account_request().send().pipeline.get_account();
    let providers = admin.admin_identity_request().send().pipeline.get_service();

    // Exercise more than one batch, including credentials with no account.
    let users = repo.db.collection::<Document>("users");
    let credentials = (0..257).map(|i| doc! {
        "_id":format!("github-{i}"), "type":"credential",
        "services":{"github":{"id":i},"resume":{"loginTokens":[{"hashedToken":format!("fixture-{i}")}]}}
    });
    users.insert_many(credentials).await.unwrap();
    // Both users signed in via dev. Only Bob can also sign in via GitHub.
    for (id, field, credential) in [
        (&bob.id, "loginCredentials", "github-256"),
        (&carol.id, "nonloginCredentials", "github-0"),
    ] {
        users
            .update_one(doc! {"_id":id}, doc! {"$push":{field:{"id":credential}}})
            .await
            .unwrap();
        for (collection, key) in [
            ("sessions", "userId"),
            ("rustShellLoginGrants", "accountId"),
        ] {
            repo.db
                .collection::<Document>(collection)
                .insert_one(doc! {"_id":id,key:id})
                .await
                .unwrap();
        }
    }

    let response = providers.sign_out_provider_request().send().promise.await?;
    assert_eq!(
        outcome(response.get()?.get_result()?).err(),
        Some(FailureCode::InvalidInput)
    );
    let links = repo.db.collection::<Document>("rustShellLinkedSessions");
    assert_eq!(
        links
            .count_documents(doc! {"accountId":&bob.id})
            .await
            .unwrap(),
        2
    );
    let mut request = providers.sign_out_provider_request();
    request.get().set_kind(Kind::Github);
    let response = request.send().promise.await?;
    outcome(response.get()?.get_result()?).unwrap();

    let active = doc! {
        "services.github":{"$exists":true},
        "services.resume.loginTokens.0":{"$exists":true}
    };
    assert_eq!(users.count_documents(active).await.unwrap(), 0);
    for (id, retained) in [(&bob.id, false), (&carol.id, true)] {
        assert_eq!(
            users
                .find_one(doc! {"_id":id,"services.resume.loginTokens.0":{"$exists":true}})
                .await
                .unwrap()
                .is_some(),
            retained
        );
        for (collection, key) in [
            ("sessions", "userId"),
            ("rustShellLoginGrants", "accountId"),
            ("rustShellLinkedSessions", "accountId"),
        ] {
            assert_eq!(
                repo.db
                    .collection::<Document>(collection)
                    .find_one(doc! {key:id})
                    .await
                    .unwrap()
                    .is_some(),
                retained,
                "{collection}"
            );
        }
    }
    Ok(())
}
