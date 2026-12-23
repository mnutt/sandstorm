use super::*;
use crate::repository::{observation::network_read, test_replica::fixture};
use std::time::Duration;

async fn drain_changes(repo: &Repository, id: &str) {
    let mut marker = repo.session_readiness.subscribe(id);
    repo.db
        .collection::<Document>("sessions")
        .insert_one(doc! {"_id":id})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), marker.changes.changed())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn owner_renewal_accounts_for_activity_without_waking_unrelated_proofs() {
    let (_dir, _mongo, repo) = fixture().await;
    tokio::time::timeout(
        Duration::from_secs(5),
        repo.changes.subscribe().wait_for(|s| s.ready),
    )
    .await
    .unwrap()
    .unwrap();
    let cookie = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let account = repo.authorize(&cookie).await.unwrap().account_id;
    let col = |name| repo.db.collection::<Document>(name);
    col("settings")
        .insert_one(doc! {"_id":"quotaEnabled","value":true})
        .await
        .unwrap();
    col("grains").insert_one(doc! {"_id":"grain","userId":&account,"appId":"app","packageId":"pkg","identityId":"a".repeat(64)}).await.unwrap();
    col("apiTokens")
        .insert_one(doc! {"_id":"saved","grainId":"grain","owner":{"user":{"accountId":&account}}})
        .await
        .unwrap();
    // Both representations occur in account-grain eligibility queries.
    let view = repo
        .issue_account_session(&cookie, "grain", "https://example.org")
        .await
        .unwrap();
    repo.session_authority(&mut repo.gateway_snapshot().await.unwrap(), &view.lease)
        .await
        .unwrap();
    col("grains")
        .update_one(doc! {"_id":"grain"}, doc! {"$set":{"suspended":false}})
        .await
        .unwrap();
    let view = repo
        .issue_account_session(&cookie, "grain", "https://example.org")
        .await
        .unwrap();
    repo.session_authority(&mut repo.gateway_snapshot().await.unwrap(), &view.lease)
        .await
        .unwrap();
    let old = DateTime::from_millis(100);
    col("grains")
        .update_one(doc! {"_id":"grain"}, doc! {"$set":{"lastUsed":old}})
        .await
        .unwrap();
    col("users")
        .update_one(doc! {"_id":&account}, doc! {"$set":{"lastActive":old}})
        .await
        .unwrap();
    drain_changes(&repo, "before-renewal").await;
    let metadata = repo.network_watch(Some(&view.lease));
    let proof_changes = metadata.changes.subscribe();
    repo.store_session_view(&view.lease, &doc! {"description":"Browser view"}, &[true])
        .await
        .unwrap();
    drain_changes(&repo, "stored-view").await;
    assert!(!proof_changes.has_changed().unwrap());
    col("sessions")
        .update_one(
            doc! {"_id":&view.lease},
            doc! {"$set":{"permissions":[false],"denied":"closed"}},
        )
        .await
        .unwrap();
    drain_changes(&repo, "mixed-view").await;
    assert!(proof_changes.has_changed().unwrap());
    col("sessions")
        .update_one(doc! {"_id":&view.lease}, doc! {"$unset":{"denied":1}})
        .await
        .unwrap();
    let other = repo.network_watch(Some("other-view"));
    let mut changes = other.changes.subscribe();
    other
        .stable_proof(&mut changes, || async {
            network_read("apiTokens", "*");
            network_read("users", &account);
            Ok(())
        })
        .await
        .unwrap();
    let bell = repo.notification_list_changes.subscribe();
    let installs = repo.installation_changes.subscribe();
    let list = repo.grain_list_changes.subscribe();
    assert_eq!(
        repo.keep_owner_session(&cookie, &view.lease, "grain")
            .await
            .unwrap(),
        Some(account.clone())
    );
    drain_changes(&repo, "after-renewal").await;
    assert!(!changes.has_changed().unwrap());
    assert!(!bell.has_changed().unwrap());
    assert!(!installs.has_changed().unwrap());
    assert!(list.has_changed().unwrap());
    for (name, id, field) in [
        ("grains", "grain", "lastUsed"),
        ("users", account.as_str(), "lastActive"),
        ("apiTokens", "saved", "lastUsed"),
    ] {
        let row = col(name).find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(row.get_datetime(field).unwrap() > &old);
    }
    col("apiTokens")
        .update_one(
            doc! {"_id":"saved"},
            doc! {"$set":{"lastUsed":old,"revoked":true}},
        )
        .await
        .unwrap();
    drain_changes(&repo, "after-revoke").await;
    assert!(changes.has_changed().unwrap());
    for flag in [
        mongodb::bson::Bson::Boolean(true),
        mongodb::bson::Bson::String("malformed".into()),
    ] {
        col("grains")
            .update_one(
                doc! {"_id":"grain"},
                doc! {"$set":{"suspended":flag,"lastUsed":old}},
            )
            .await
            .unwrap();
        assert!(repo
            .keep_owner_session(&cookie, &view.lease, "grain")
            .await
            .is_err());
        assert!(repo
            .session_authority(&mut repo.gateway_snapshot().await.unwrap(), &view.lease)
            .await
            .is_err());
        assert!(repo
            .issue_account_session(&cookie, "grain", "https://example.org")
            .await
            .is_err());
        assert_eq!(
            col("grains")
                .find_one(doc! {"_id":"grain"})
                .await
                .unwrap()
                .unwrap()
                .get_datetime("lastUsed")
                .unwrap(),
            &old
        );
    }
}

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn cancelled_native_close_finishes_deleting_the_lease() {
    let (_dir, _mongo, repo) = fixture().await;
    let lease = "ro-closing";
    let rows = repo.db.collection::<Document>("sessions");
    rows.insert_one(doc! {"_id":lease,"rustShellSession":true,"rustOwnerLogin":"owner"})
        .await
        .unwrap();
    tokio::task::LocalSet::new()
        .run_until(async {
            // No Lease capability or TTL can perform a second cleanup in this fixture.
            crate::grain::tests::cancel_native_close(repo, lease).await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while rows.find_one(doc! {"_id":lease}).await.unwrap().is_some() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        })
        .await;
}

#[tokio::test]
#[ignore = "owns an isolated Mongo replica set"]
async fn resume_loaded_views_across_lost_replies_and_gateway_reopens() {
    let (_dir, _mongo, repo) = fixture().await;
    let cookie = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let account = repo.authorize(&cookie).await.unwrap().account_id;
    let origin = "https://example.org";
    let col = |name| repo.db.collection::<Document>(name);
    col("grains").insert_one(doc! {"_id":"grain","userId":&account,"appId":"app","packageId":"pkg","identityId":"a".repeat(64),"private":true}).await.unwrap();
    let sessions = col("sessions");
    let request = |lease: &str, key: &str| Resume {
        lease: lease.into(),
        generation: u32::from(!lease.is_empty()),
        key: if lease.is_empty() {
            secret().unwrap()
        } else {
            key.into()
        },
    };
    let first = request("", "");
    let view = repo
        .open_account_session(&cookie, "grain", origin, Some(&first))
        .await
        .unwrap();
    let id = &view.lease;
    let second = request(id, &first.key);
    let open = |r| repo.open_account_session(&cookie, "grain", origin, Some(r));
    assert!(open(&second).await.is_err());
    let attempt = repo.begin_browser_open(id, &view.origin).await.unwrap();
    repo.finish_browser_open(id, &attempt, Ok(()))
        .await
        .unwrap();
    // The gateway has reopened the backend but its first response is outstanding.
    let _pending = repo.begin_browser_open(id, &view.origin).await.unwrap();
    repo.end_previous_native_sessions().await.unwrap();
    let wrong = request(id, "wrong");
    assert!(open(&wrong).await.is_err());
    assert!(repo
        .open_account_session(&cookie, "grain", "https://other.example", Some(&second))
        .await
        .is_err());
    assert_eq!(open(&second).await.unwrap().url, view.url);
    assert!(open(&second).await.is_err());
    // Lose the first reply. The client can still advance using its original key.
    let third = Resume {
        generation: 2,
        ..request(id, &first.key)
    };
    assert_eq!(open(&third).await.unwrap().url, view.url);
    assert!(open(&second).await.is_err());
    let old = second.generation;
    repo.release_account_session(id, Some(old)).await.unwrap();
    assert!(repo
        .renew_account_session(&cookie, id, "grain", true, Some(old))
        .await
        .is_err());
    let current = third.generation;
    assert!(!repo.expired_recoverable_view(id, current).await);
    repo.renew_account_session(&cookie, id, "grain", true, Some(current))
        .await
        .unwrap();
    sessions
        .update_one(doc! {"_id":id}, doc! {"$set":{"rustShellLeaseExpires":0}})
        .await
        .unwrap();
    assert!(repo.expired_recoverable_view(id, current).await);
    assert!(!repo.expired_recoverable_view(id, old).await);
    // An inactive row cannot serve app traffic or renew itself. Only a
    // reauthorized browser can claim it within the retention window.
    let saved = sessions.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let now = DateTime::now().timestamp_millis();
    assert!(
        saved
            .get_datetime("rustNativeExpiresAt")
            .unwrap()
            .timestamp_millis()
            > now + 23 * 3_600_000
    );
    assert!(repo.begin_browser_open(id, &view.origin).await.is_err());
    assert!(repo
        .renew_account_session(&cookie, id, "grain", true, Some(current))
        .await
        .is_err());
    repo.end_previous_native_sessions().await.unwrap();
    let wrong_key = Resume {
        generation: 3,
        ..request(id, "wrong")
    };
    let overnight = Resume {
        generation: 3,
        ..request(id, &first.key)
    };
    assert!(open(&wrong_key).await.is_err());
    assert_eq!(open(&overnight).await.unwrap().url, view.url);
    repo.begin_browser_open(id, &view.origin).await.unwrap();
    sessions
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{
                "rustShellLeaseExpires":0,"rustNativeExpiresAt":DateTime::from_millis(0)
            }},
        )
        .await
        .unwrap();
    assert!(
        !repo
            .expired_recoverable_view(id, overnight.generation)
            .await
    );
    let expired = Resume {
        generation: 4,
        ..request(id, &first.key)
    };
    assert!(open(&expired).await.is_err());

    let link = "share";
    let token = crate::repository::token_hash(link);
    col("apiTokens").insert_one(doc!{"_id":&token,"accountId":&account,"grainId":"grain","forSharing":true,"owner":{"webkey":null},"roleAssignment":{"allAccess":null}}).await.unwrap();
    let mount = crate::repository::SharedMount {
        origin,
        domain: None,
        cookie: None,
    };
    let login = hash(&cookie);
    for identity in [None, Some(login.as_str())] {
        let first = request("", "");
        let view = repo
            .open_shared_session(link, "old", mount, identity, Some(&first))
            .await
            .unwrap()
            .unwrap();
        let id = &view.lease;
        let attempt = repo.begin_browser_open(id, &view.origin).await.unwrap();
        repo.finish_browser_open(id, &attempt, Ok(()))
            .await
            .unwrap();
        sessions
            .update_one(doc! {"_id":id}, doc! {"$set":{"rustShellLeaseExpires":0}})
            .await
            .unwrap();
        let second = request(id, &first.key);
        let other = if identity.is_some() {
            None
        } else {
            Some(login.as_str())
        };
        assert!(repo
            .open_shared_session(link, "other", mount, other, Some(&second))
            .await
            .is_err());
        let resumed = repo
            .open_shared_session(link, "new", mount, identity, Some(&second))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.url, view.url);
        repo.release_shared_session(id, &token, Some(first.generation))
            .await
            .unwrap();
        assert!(repo
            .try_renew_shared_session(id, "old", &token, identity)
            .await
            .is_err());
        repo.try_renew_shared_session(id, "new", &token, identity)
            .await
            .unwrap();
        let saved = sessions.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(
            saved
                .get_datetime("rustNativeExpiresAt")
                .unwrap()
                .timestamp_millis()
                > now + 23 * 3_600_000
        );
        repo.release_shared_session(id, &token, Some(second.generation))
            .await
            .unwrap();
        let retry = Resume {
            generation: 2,
            ..request(id, &first.key)
        };
        assert!(repo
            .open_shared_session(link, "closed", mount, identity, Some(&retry))
            .await
            .is_err());
    }
}
