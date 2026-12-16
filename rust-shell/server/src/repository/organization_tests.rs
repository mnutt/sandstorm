//! Native equivalents of the organization membership and login regression.
use super::{grain_policy::credential_in_organization, test_replica, test_rpc, Error, Repository};
use crate::shell_capnp::DirectAccess;
use axum::http::StatusCode;
use mongodb::bson::{doc, Document};
use std::sync::Arc;

fn rules() -> Document {
    doc! {
        "emailToken": {"enabled":true, "domain":"*.example.com,example.org"},
        "google": {"enabled":true, "domain":"example.com"},
        "ldap": {"enabled":true}, "oidc": {"enabled":true}, "saml": {"enabled":true},
    }
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn organization_membership_rpc() {
    test_rpc::run(check_directory).await;
}

async fn check_directory(repo: Arc<Repository>) -> capnp::Result<()> {
    let admin = test_rpc::login(&repo, "Alice").await;
    let account = admin.shell.account_request().send().pipeline.get_account();
    let membership = rules();
    repo.db
        .collection::<Document>("settings")
        .insert_one(doc! {"_id":"organizationMembership", "value":&membership})
        .await
        .unwrap();

    // The directory computes membership in MongoDB. Check it against the
    // same cases as the Rust predicate used at login.
    let cases = [
        (
            "outside",
            doc! {"email":{"email":"user@outside.test"}},
            false,
        ),
        (
            "wildcard",
            doc! {"email":{"email":"user@dept.example.com"}},
            true,
        ),
        ("exact", doc! {"email":{"email":"user@example.org"}}, true),
        ("hosted", doc! {"google":{"hd":"example.com"}}, true),
        ("other", doc! {"google":{"hd":"outside.test"}}, false),
        ("ldap", doc! {"ldap":{"id":"ldap-user"}}, true),
        ("oidc", doc! {"oidc":{"id":"oidc-user"}}, true),
        ("saml", doc! {"saml":{"id":"saml-user"}}, true),
    ];
    let mut users = Vec::new();
    for (id, services, expected) in &cases {
        let credential = doc! {"_id":*id, "type":"credential", "services":services};
        assert_eq!(
            credential_in_organization(&membership, &credential),
            *expected,
            "{id}"
        );
        users.push(credential);
    }
    // A second login credential can qualify the account. A linked non-login
    // credential can be a member without granting membership to its account.
    users.extend([
        doc! {"_id":"member", "type":"account", "loginCredentials":[{"id":"outside"},{"id":"wildcard"}],
            "nonloginCredentials":[{"id":"hosted"},{"id":"ldap"},{"id":"oidc"},{"id":"saml"}]},
        doc! {"_id":"visitor", "type":"account", "loginCredentials":[{"id":"other"}],
            "nonloginCredentials":[{"id":"exact"}]},
    ]);
    repo.db
        .collection::<Document>("users")
        .insert_many(users)
        .await
        .unwrap();

    for (id, access, expected_count) in [
        ("member", DirectAccess::Member, 6),
        ("visitor", DirectAccess::None, 2),
    ] {
        let mut request = account.read_user_request();
        request.get().set_id(id);
        let response = request.send().promise.await?;
        let user = test_rpc::outcome(response.get()?.get_result()?).unwrap();
        assert_eq!(user.get_effective_access()?, access, "{id}");
        let credentials = user.get_credentials()?;
        assert_eq!(credentials.len(), expected_count);
        for credential in credentials {
            let key = credential.get_id()?.to_str()?;
            let (_, _, expected) = cases.iter().find(|(id, _, _)| *id == key).unwrap();
            assert_eq!(credential.get_organization_member(), *expected, "{key}");
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn organization_login_validation() {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let settings = repo.db.collection::<Document>("settings");
    settings
        .insert_one(doc! {"_id":"emailToken", "value":true})
        .await
        .unwrap();
    let member = "member@dept.example.com";
    let outsider = "outsider@outside.test";
    // Both users were eligible when they requested sign-in. Apply the
    // restriction before login so the login transaction must check it again.
    let inside = repo.prepare_login_email(member, "inside").await.unwrap();
    let outside = repo.prepare_login_email(outsider, "outside").await.unwrap();
    repo.db.collection::<Document>("users").insert_many([
        doc! {"_id":"member", "type":"account", "loginCredentials":[{"id":"personal"},{"id":inside.credential_id}]},
        doc! {"_id":"personal", "type":"credential", "services":{"email":{"email":"personal@outside.test"}}},
        doc! {"_id":"visitor", "type":"account", "loginCredentials":[{"id":outside.credential_id}]},
    ]).await.unwrap();
    settings
        .insert_many([
            doc! {"_id":"organizationSettings", "value":{"disallowGuests":true}},
            doc! {"_id":"organizationMembership", "value":rules()},
        ])
        .await
        .unwrap();
    let denial = repo
        .login_with_email(outsider, "outside", None)
        .await
        .err()
        .unwrap();
    assert_eq!(denial, Error::OrganizationMembershipRequired);
    let public: crate::application_error::Error = denial.into();
    assert_eq!(
        public,
        (StatusCode::FORBIDDEN, "User not in organization.".into())
    );

    // Membership cannot override a disabled login method.
    let email_login = async |enabled| {
        settings
            .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":enabled}})
            .await
            .unwrap();
    };
    email_login(false).await;
    assert!(matches!(
        repo.login_with_email(member, "inside", None).await,
        Err(Error::Invalid("Email login is disabled."))
    ));
    email_login(true).await;
    let login = repo.login_with_email(member, "inside", None).await.unwrap();
    assert_eq!(
        repo.authorize(&login.token).await.unwrap().account_id,
        "member"
    );
}
