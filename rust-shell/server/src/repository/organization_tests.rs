//! Native equivalents of the organization membership and login regression.
use super::{grain_policy::credential_in_organization, test_replica, test_rpc, Error, Repository};
use crate::shell_capnp::DirectAccess;
use axum::http::StatusCode;
use mongodb::bson::{doc, Document};
use std::sync::Arc;

fn rules() -> Document {
    doc! {
        "emailToken": {"enabled":true, "domain":" leading.test, *.example.com , example.org, trailing.test "},
        "google": {"enabled":true, "domain":"example.com"},
        "ldap": {"enabled":true}, "oidc": {"enabled":true}, "saml": {"enabled":true},
    }
}

fn credential_cases() -> Vec<(&'static str, Document, bool)> {
    vec![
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
        (
            "leading",
            doc! {"email":{"email":"user@leading.test"}},
            false,
        ),
        (
            "trailing",
            doc! {"email":{"email":"user@trailing.test"}},
            false,
        ),
        (
            "mixed",
            doc! {"email":{"email":"user@outside.test"},"ldap":{"id":"mixed"}},
            false,
        ),
        ("empty", doc! {"ldap":null,"oidc":false,"saml":""}, false),
    ]
}

#[test]
fn organization_credential_membership() {
    let membership = rules();
    for (id, services, expected) in credential_cases() {
        assert_eq!(
            credential_in_organization(&membership, &doc! {"services":services}),
            expected,
            "{id}"
        );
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

    // The member qualifies through the second login credential. The visitor
    // has a matching email only among credentials that cannot sign in.
    let accounts = [
        (
            "member",
            DirectAccess::Member,
            &["outside", "wildcard"][..],
            &["hosted", "ldap", "oidc", "saml"][..],
        ),
        (
            "visitor",
            DirectAccess::None,
            &["other", "mixed", "leading", "trailing", "empty"][..],
            &["exact"][..],
        ),
    ];
    let cases = credential_cases();
    let mut users: Vec<_> = cases
        .iter()
        .map(|(id, services, _)| doc! {"_id":*id, "type":"credential", "services":services})
        .collect();
    let refs = |ids: &[&str]| ids.iter().map(|id| doc! {"id":*id}).collect::<Vec<_>>();
    for (id, _, login, linked) in accounts {
        users.push(doc! {"_id":id, "type":"account",
        "loginCredentials":refs(login), "nonloginCredentials":refs(linked)});
    }
    repo.db
        .collection::<Document>("users")
        .insert_many(users)
        .await
        .unwrap();

    for (id, access, login, linked) in accounts {
        let mut request = account.read_user_request();
        request.get().set_id(id);
        let response = request.send().promise.await?;
        let user = test_rpc::outcome(response.get()?.get_result()?).unwrap();
        assert_eq!(user.get_effective_access()?, access, "{id}");

        let expected = login
            .iter()
            .chain(linked)
            .map(|key| {
                let (_, _, member) = cases.iter().find(|(name, _, _)| name == key).unwrap();
                (*key, login.contains(key), *member)
            })
            .collect::<Vec<_>>();
        let mut actual = Vec::new();
        for credential in user.get_credentials()? {
            actual.push((
                credential.get_id()?.to_str()?,
                credential.get_login(),
                credential.get_organization_member(),
            ));
        }
        assert_eq!(actual, expected, "{id}");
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
    // Creating a credential is an input validation step (400). Signing in
    // with an existing credential is a permission check (403).
    let creation = repo
        .prepare_login_email("new@outside.test", "new")
        .await
        .err()
        .unwrap();
    let public: crate::application_error::Error = creation.into();
    assert_eq!(
        public,
        (StatusCode::BAD_REQUEST, "User not in organization.".into())
    );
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
