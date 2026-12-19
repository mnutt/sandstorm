//! Session revocation uses the same Mongo records as normal authorization.
use crate::repository::{hash, test_replica::fixture, token_hash, Error};
use mongodb::bson::{doc, DateTime, Document};

fn resume(login: &str, when: DateTime) -> Document {
    doc! {"hashedToken":login,"when":when}
}

fn linked(cookie: &str, account: &str, login: &str, expiry: DateTime) -> Document {
    doc! {"_id":hash(cookie),"accountId":account,"loginHash":login,
    "expires":expiry.timestamp_millis(),"expiresAt":expiry}
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn native_login_uses_the_original_ninety_day_deadline() {
    let (_dir, _process, repo) = fixture().await;
    let first = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap();
    let account = repo.authorize(&first.token).await.unwrap();
    let ninety_days = 90_i64 * 24 * 60 * 60 * 1000;
    assert_eq!(
        account.expires,
        account.login_issued_at.timestamp_millis() + ninety_days
    );

    let expected = account.expires;
    let row = repo
        .db
        .collection::<Document>("rustShellLinkedSessions")
        .find_one(doc! {"_id":hash(&first.token)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.get_datetime("expiresAt").unwrap().timestamp_millis(),
        expected
    );
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn logout_other_sessions_rotates_only_the_surviving_login() {
    let (_dir, _process, repo) = fixture().await;
    let users = repo.db.collection::<Document>("users");
    let sessions = repo.db.collection::<Document>("rustShellLinkedSessions");
    let now = DateTime::now();
    let hour = 60 * 60 * 1000;
    let expiry = DateTime::from_millis(now.timestamp_millis() + 12 * hour);
    // The surviving source login expires before its linked session. Rotation
    // must preserve its original 90-day deadline.
    let when = DateTime::from_millis(now.timestamp_millis() - (90 * 24 - 6) * hour);
    let current = hash("current-cookie");
    let independent = hash("independent-cookie");
    let unrelated = hash("unrelated-cookie");
    let source = token_hash("original-login");
    let independent_source = token_hash("independent-login");
    let login = source.as_str();
    let second_login = independent_source.as_str();
    let credential_tokens = vec![
        resume("credential-one", when),
        resume("credential-two", now),
    ];
    let other_credential = doc! {"_id":"other-credential","type":"credential",
    "services":{"resume":{"loginTokens":&credential_tokens}}};
    // Deliberately reuse the same source hash on the other account. Revocation
    // of accounts, or credentials must be account scoped.
    let other_account = doc! {"_id":"other","type":"account","loginCredentials":[{"id":"other-credential"}],
    "services":{"resume":{"loginTokens":[resume(login,now)]}}};
    users.insert_many([
        doc! {"_id":"subject","type":"account","loginCredentials":[{"id":"first"},{"id":"second"},{"id":"other"},{"id":"subject"}],
            "nonloginCredentials":[{"id":"other-credential"}],
            "services":{"resume":{"loginTokens":[resume(second_login,now),resume(login,when)]}}},
        doc! {"_id":"first","type":"credential","services":{"email":{"email":"first@example.test"},"resume":{"loginTokens":&credential_tokens}}},
        doc! {"_id":"second","type":"credential","services":{"resume":{"loginTokens":&credential_tokens}}},
        other_credential.clone(), other_account.clone(),
    ]).await.unwrap();
    let other_session = linked(&unrelated, "other", login, expiry);
    sessions
        .insert_many([
            linked(&current, "subject", login, expiry),
            linked(&independent, "subject", second_login, expiry),
            other_session.clone(),
        ])
        .await
        .unwrap();
    let sibling = hash("sibling-cookie");
    sessions
        .insert_one(linked(&sibling, "subject", login, expiry))
        .await
        .unwrap();
    for cookie in [&current, &sibling, &independent] {
        assert_eq!(repo.authorize(cookie).await.unwrap().account_id, "subject");
    }
    let deadline = when.timestamp_millis() + 90 * 24 * hour;
    assert_eq!(repo.authorize(&current).await.unwrap().expires, deadline);
    let views = repo.db.collection::<Document>("sessions");
    let api_tokens = repo.db.collection::<Document>("apiTokens");
    let api_hosts = repo.db.collection::<Document>("apiHosts");
    let mut expected_views = Vec::new();
    let mut expected_tokens = Vec::new();
    for (label, cookie, account, keep) in [
        ("current", &current, "subject", true),
        ("sibling", &sibling, "subject", false),
        ("independent", &independent, "subject", false),
        ("unrelated", &unrelated, "other", true),
    ] {
        let requester = format!("{label}-rustOwnerLogin");
        for binding in ["rustOwnerLogin", "rustRecipientLogin", "rustSharedLogin"] {
            let id = format!("{label}-{binding}");
            let mut view =
                doc! {"_id":&id,"grainId":"grain","userId":account,(binding):hash(cookie)};
            if binding == "rustRecipientLogin" {
                view.extend(doc! {"powerboxRequest":{"requestingSession":&requester},
                "powerboxView":{"fulfill":{"token":&id}}});
                let digest = token_hash(&id);
                api_tokens
                    .insert_one(doc! {"_id":&digest,"hasApiHost":true,
                    "owner":{"clientPowerboxRequest":{"sessionId":&requester}}})
                    .await
                    .unwrap();
                api_hosts
                    .insert_one(doc! {"_id":&id,"hash2":token_hash(&digest)})
                    .await
                    .unwrap();
                expected_tokens.push((id.clone(), keep));
            }
            views.insert_one(view).await.unwrap();
            expected_views.push((id, keep));
        }
    }
    // An obsolete provider references a retained result owned by another requester.
    // Closing it must respect the requester's ownership of the result.
    views
        .insert_many([
            doc! {"_id":"obsolete-provider","userId":"subject","rustOwnerLogin":hash(&sibling),
            "powerboxRequest":{"requestingSession":"sibling-rustOwnerLogin"},
            "powerboxView":{"fulfill":{"token":"current-rustRecipientLogin"}}},
            doc! {"_id":"legacy-view","userId":"subject","grainId":"grain"},
            doc! {"_id":"guest-view","grainId":"grain"},
        ])
        .await
        .unwrap();
    expected_views.extend([
        ("obsolete-provider".to_owned(), false),
        ("legacy-view".to_owned(), false),
        ("guest-view".to_owned(), true),
    ]);
    repo.logout_other_sessions(&current).await.unwrap();

    for (id, keep) in expected_views {
        assert_eq!(
            views.find_one(doc! {"_id":&id}).await.unwrap().is_some(),
            keep,
            "view {id}"
        );
    }
    for (id, keep) in expected_tokens {
        assert_eq!(
            api_tokens
                .find_one(doc! {"_id":token_hash(&id)})
                .await
                .unwrap()
                .is_some(),
            keep,
            "token {id}"
        );
        assert_eq!(
            api_hosts
                .find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .is_some(),
            keep,
            "API host {id}"
        );
    }
    let survivor = repo.authorize(&current).await.unwrap();
    assert_eq!(survivor.account_id, "subject");
    assert_eq!(survivor.expires, deadline);
    let row = sessions
        .find_one(doc! {"_id":hash(&current)})
        .await
        .unwrap()
        .unwrap();
    let rotated = row.get_str("loginHash").unwrap();
    assert!(!rotated.is_empty() && rotated != login && rotated != second_login);
    let tokens = super::at(&survivor.user, "services.resume.loginTokens")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(tokens.len(), 1);
    let retained = tokens[0].as_document().unwrap();
    assert_eq!(retained.get_str("hashedToken").unwrap(), rotated);
    assert_eq!(retained.get_datetime("when").unwrap(), &when);
    for cookie in [&sibling, &independent] {
        assert!(matches!(
            repo.authorize(cookie).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            repo.logout_other_sessions(cookie).await,
            Err(Error::Unauthorized)
        ));
    }
    assert_eq!(
        sessions
            .count_documents(doc! {"accountId":"subject"})
            .await
            .unwrap(),
        1
    );
    for id in ["first", "second"] {
        let credential = users.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(super::at(&credential, "services.resume.loginTokens")
            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty)));
    }
    assert_eq!(
        users
            .find_one(doc! {"_id":"other-credential"})
            .await
            .unwrap(),
        Some(other_credential)
    );
    assert_eq!(
        users.find_one(doc! {"_id":"other"}).await.unwrap(),
        Some(other_account)
    );
    assert_eq!(
        sessions
            .find_one(doc! {"_id":hash(&unrelated)})
            .await
            .unwrap(),
        Some(other_session)
    );
    assert_eq!(
        repo.authorize(&unrelated).await.unwrap().account_id,
        "other"
    );
}

async fn seed_bound_views(repo: &super::Repository, cookie: &str, account: &str) {
    let key = hash(cookie);
    let requester = format!("{key}-rustOwnerLogin");
    for binding in ["rustOwnerLogin", "rustRecipientLogin", "rustSharedLogin"] {
        let id = format!("{key}-{binding}");
        let mut row = doc! {"_id":&id,"rustShellSession":true,"userId":account,"grainId":"grain",(binding):&key};
        if binding == "rustRecipientLogin" {
            row.extend(doc! {"powerboxRequest":{"requestingSession":&requester},"powerboxView":{"fulfill":{"token":&id}}});
            repo.db
                .collection::<Document>("apiTokens")
                .insert_one(doc! {
                    "_id":token_hash(&id),"owner":{"clientPowerboxRequest":{"sessionId":&requester}}
                })
                .await
                .unwrap();
        }
        repo.db
            .collection::<Document>("sessions")
            .insert_one(row)
            .await
            .unwrap();
    }
}

async fn assert_cookie_state(repo: &super::Repository, cookie: &str, present: bool) {
    let key = hash(cookie);
    assert_eq!(
        repo.find("rustShellLinkedSessions", doc! {"_id":&key})
            .await
            .unwrap()
            .is_some(),
        present
    );
    for binding in ["rustOwnerLogin", "rustRecipientLogin", "rustSharedLogin"] {
        let id = format!("{key}-{binding}");
        assert_eq!(
            repo.find("sessions", doc! {"_id":&id})
                .await
                .unwrap()
                .is_some(),
            present,
            "view {binding}"
        );
    }
    let result = token_hash(&format!("{key}-rustRecipientLogin"));
    assert_eq!(
        repo.find("apiTokens", doc! {"_id":result})
            .await
            .unwrap()
            .is_some(),
        present,
        "pending result"
    );
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn replacing_and_revoking_cookies_closes_only_their_bound_views() {
    let (_dir, _process, repo) = fixture().await;
    let original = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let sibling = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let alice = repo.authorize(&original).await.unwrap().account_id;
    for cookie in [&original, &sibling] {
        seed_bound_views(&repo, cookie, &alice).await;
    }
    // Rejected replacement must leave the browser's original login usable.
    assert!(repo
        .login_with_dev_account("Invalid", true, Some(&original))
        .await
        .is_err());
    assert_cookie_state(&repo, &original, true).await;
    let native = repo
        .login_with_dev_account("Bob", true, Some(&original))
        .await
        .unwrap()
        .token;
    let bob = repo.authorize(&native).await.unwrap().account_id;
    assert_ne!(alice, bob);
    assert_cookie_state(&repo, &original, false).await;
    assert_cookie_state(&repo, &sibling, true).await;
    seed_bound_views(&repo, &native, &bob).await;

    repo.revoke(&native).await.unwrap();
    repo.revoke(&native).await.unwrap();
    assert_cookie_state(&repo, &native, false).await;
    assert_cookie_state(&repo, &sibling, true).await;
    assert_eq!(repo.authorize(&sibling).await.unwrap().account_id, alice);
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn native_logout_reclaims_only_its_own_resume_token() {
    let (_dir, _process, repo) = fixture().await;
    let first = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap();
    let account = repo.authorize(&first.token).await.unwrap();
    let users = repo.db.collection::<Document>("users");
    let owner = doc! {"_id":&account.account_id};
    let now = DateTime::now();
    let expired = DateTime::from_millis(now.timestamp_millis() - super::RESUME_LIFETIME_MS - 1);
    let meteor = resume("live-meteor-session", now);
    users.update_one(owner.clone(), doc! {"$push":{"services.resume.loginTokens":{"$each":[
        &meteor, resume("abandoned",expired), doc!{"hashedToken":"old-numeric","when":expired.timestamp_millis()}
    ]}}}).await.unwrap();
    let second = repo
        .login_with_dev_account("Bob", true, Some(&first.token))
        .await
        .unwrap();
    assert!(repo.authorize(&first.token).await.is_err());
    repo.expire_resume_tokens().await.unwrap();
    assert!(repo.authorize(&second.token).await.is_ok());
    repo.revoke(&second.token).await.unwrap();
    let user = users.find_one(owner).await.unwrap().unwrap();
    assert_eq!(
        super::at(&user, "services.resume.loginTokens")
            .unwrap()
            .as_array()
            .unwrap(),
        &vec![mongodb::bson::Bson::Document(meteor)]
    );
}
