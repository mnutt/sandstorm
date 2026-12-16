use super::*;
use crate::repository::test_replica::fixture;
use tokio::time::timeout;

async fn ready(repo: &Repository) {
    timeout(
        Duration::from_secs(5),
        repo.grain_session_changes.subscribe().wait_for(|s| s.ready),
    )
    .await
    .unwrap()
    .unwrap();
}

async fn publish(repo: &Repository, lease: &str, offer: Document) {
    assert_eq!(
        repo.db
            .collection::<Document>("sessions")
            .update_one(
                doc! {"_id":lease},
                doc! {"$set":{"powerboxView":{"offer":offer}}}
            )
            .await
            .unwrap()
            .matched_count,
        1
    );
}

async fn wait(
    repo: &Repository,
    lease: &str,
    binding: ViewOfferLease<'_>,
) -> Result<ViewOffer, Error> {
    timeout(
        Duration::from_secs(5),
        repo.wait_for_view_offer(lease, binding),
    )
    .await
    .expect("view offer wait")
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn saved_offer_wakes_only_bound_lease_and_is_taken_once() {
    let (_dir, _mongo, repo) = fixture().await;
    ready(&repo).await;
    let login = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let account = repo.authorize(&login).await.unwrap().account_id;
    let binding = ViewOfferLease::Account { login: &login };
    let lease = "ro-collection";
    repo.db
        .collection::<Document>("grains")
        .insert_many([
            doc! {"_id":"collection","userId":&account,"identityId":"identity","private":true},
            doc! {"_id":"target","userId":"sharer","private":true},
        ])
        .await
        .unwrap();
    let sessions = repo.db.collection::<Document>("sessions");
    sessions.insert_one(doc! {"_id":lease,"grainId":"collection","rustShellSession":true,
        "userId":&account,"identityId":"identity","rustOwnerLogin":hash(&login),"rustShellLeaseExpires":DateTime::now().timestamp_millis()+60_000,
        "powerboxView":{"fulfill":{"token":"result"}}}).await.unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    let saved = doc! {"_id":"saved","owner":{"user":{"accountId":&account,"title":"Legacy title","denormalizedGrainMetadata":{}}},
    "grainId":"target","accountId":"sharer","requirements":[{"permissionsHeld":{"grainId":"collection","accountId":&account,"permissions":[]}}]};
    tokens.insert_one(saved.clone()).await.unwrap();
    let waiters = [
        repo.wait_for_view_offer(lease, binding),
        repo.wait_for_view_offer(lease, binding),
    ];
    let [first, second] = waiters;
    tokio::pin!(first, second);
    assert!(timeout(Duration::from_millis(100), &mut first)
        .await
        .is_err());
    assert!(timeout(Duration::from_millis(100), &mut second)
        .await
        .is_err());
    assert_eq!(
        at(
            &sessions
                .find_one(doc! {"_id":lease})
                .await
                .unwrap()
                .unwrap(),
            "powerboxView.fulfill.token"
        ),
        Some(&Bson::String("result".into()))
    );
    publish(&repo, lease, doc! {"uiView":{"tokenId":"saved"}}).await;
    assert!(wait(
        &repo,
        lease,
        ViewOfferLease::Account {
            login: "wrong-cookie"
        }
    )
    .await
    .is_err());
    let (result, mut other) = timeout(
        Duration::from_secs(5),
        futures::future::select(first, second),
    )
    .await
    .unwrap()
    .factor_first();
    assert_eq!(result.unwrap(), ViewOffer::Grain("target".into()));
    assert!(timeout(Duration::from_millis(100), &mut other)
        .await
        .is_err());
    assert_eq!(
        tokens.find_one(doc! {"_id":"saved"}).await.unwrap(),
        Some(saved.clone())
    );

    for fields in [
        doc! {"owner.user.accountId":"other"},
        doc! {"frontendRef":{"email":{}}},
        doc! {"objectId":{"appRef":"x"}},
        doc! {"revoked":true},
    ] {
        let mut invalid = saved.clone();
        invalid.insert("_id", "invalid");
        tokens
            .replace_one(doc! {"_id":"invalid"}, invalid)
            .upsert(true)
            .await
            .unwrap();
        tokens
            .update_one(doc! {"_id":"invalid"}, doc! {"$set":fields})
            .await
            .unwrap();
        publish(&repo, lease, doc! {"uiView":{"tokenId":"invalid"}}).await;
        assert!(wait(&repo, lease, binding).await.is_err());
        assert!(at(
            &sessions
                .find_one(doc! {"_id":lease})
                .await
                .unwrap()
                .unwrap(),
            "powerboxView.offer.uiView"
        )
        .is_none());
    }
    // A generic offer must belong to this lease and still be live. The
    // accepted link gets its own key, independent of the temporary seal.
    let staged = "offered-object";
    let id = token_hash(staged);
    let object = doc! {"appRef":mongodb::bson::Binary {
    subtype:mongodb::bson::spec::BinarySubtype::Generic, bytes:vec![1,2,3]}};
    for (owner, revoked) in [("other", false), (lease, true), (lease, false)] {
        tokens
            .replace_one(
                doc! {"_id":&id},
                doc! {
                    "_id":&id, "owner":{"clientPowerboxOffer":{"sessionId":owner}},
                    "created":DateTime::now(), "grainId":"collection", "objectId":&object,
                    "revoked":revoked
                },
            )
            .upsert(true)
            .await
            .unwrap();
        publish(&repo, lease, doc! {"token":staged}).await;
        let result = wait(&repo, lease, binding).await;
        if owner != lease || revoked {
            assert!(result.is_err());
            assert_eq!(
                tokens
                    .count_documents(doc! {"owner.webkey":{"$exists":true}})
                    .await
                    .unwrap(),
                0
            );
            continue;
        }
        let ViewOffer::Link(link) = result.unwrap() else {
            panic!("expected capability link")
        };
        let secret = link.split_once('#').unwrap().1;
        assert_ne!(secret, staged);
        assert!(link.starts_with(&format!(
            "https://api-{}.example.org/#",
            &hash(&format!("x{secret}"))[..32]
        )));
        assert!(tokens.find_one(doc! {"_id":&id}).await.unwrap().is_none());
        let grant = tokens
            .find_one(doc! {"_id":token_hash(secret)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(grant.get_document("objectId").unwrap(), &object);
        assert_eq!(
            grant.get_document("owner").unwrap(),
            &doc! {"webkey":Bson::Null}
        );
    }
    sessions.delete_one(doc! {"_id":lease}).await.unwrap();
    assert!(timeout(Duration::from_secs(5), other)
        .await
        .unwrap()
        .is_err());
}

const SOURCE: &str = "source-collection-key";
const PARENT: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const DERIVED: &str = "Flwpn2zK0eVK8ZR0wzaBuBwerWActCzK_BdKOgdpqDg";
const LEASE: &str = "rs-collection";
fn shared<'a>(scope: &'a str, webkey: &'a str) -> ViewOfferLease<'a> {
    ViewOfferLease::Shared {
        scope,
        webkey,
        login_key: None,
        mount: SharedMount {
            origin: "https://example.org",
            domain: None,
            cookie: None,
        },
    }
}

#[test]
fn guest_variant_uses_domain_separated_source_secret() {
    assert_eq!(
        variant_ref(SOURCE, b"webkey", b"fixed-vector"),
        "vede80kwJ3s0QDhzXXLymmY2Epsy9q8b_6UP5VQ7PA4"
    );
}

async fn stage(repo: &Repository, role: Document, child: bool) -> String {
    let raw = new_sturdy_ref().unwrap();
    let mut row = doc! {"_id":token_hash(&raw),"grainId":"target","accountId":"sharer","owner":{"clientPowerboxOffer":{"sessionId":LEASE}},
    "created":DateTime::now(),"roleAssignment":role,"requirements":[{"permissionsHeld":{"grainId":"collection","tokenId":token_hash(SOURCE),"permissions":[]}}]};
    if child {
        row.insert("parentToken", token_hash(PARENT));
        row.insert("parentTokenKey", http::encrypt(&raw, PARENT).unwrap());
    }
    repo.db
        .collection::<Document>("apiTokens")
        .insert_one(row)
        .await
        .unwrap();
    publish(repo, LEASE, doc! {"uiView":{"token":&raw}}).await;
    raw
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn anonymous_accept_validates_source_and_reuses_only_equivalent_bearer_grants() {
    let (_dir, _mongo, repo) = fixture().await;
    ready(&repo).await;
    let binding = shared("scope", SOURCE);
    let tokens = repo.db.collection::<Document>("apiTokens");
    for (grain, secret) in [("collection", SOURCE), ("target", PARENT)] {
        repo.db
            .collection::<Document>("grains")
            .insert_one(doc! {"_id":grain,"userId":"sharer","private":true,"packageId":"pack"})
            .await
            .unwrap();
        tokens.insert_one(doc! {"_id":token_hash(secret),"grainId":grain,"accountId":"sharer","roleAssignment":{"allAccess":Bson::Null}}).await.unwrap();
    }
    repo.db.collection::<Document>("sessions").insert_one(doc! {"_id":LEASE,"rustShellSession":true,"grainId":"collection","hashedToken":token_hash(SOURCE),
        "rustSharedScope":"scope","parentOrigin":"https://example.org","rustShellLeaseExpires":DateTime::now().timestamp_millis()+60_000}).await.unwrap();

    let all = doc! {"allAccess":Bson::Null};
    for mutation in [
        doc! {"owner":{"clientPowerboxOffer":{"sessionId":"different-lease"}}},
        doc! {"objectId":{"appRef":"object"}},
        doc! {"frontendRef":{"http":{"url":"https://example.org"}}},
        doc! {"requirements":[{"tokenValid":"missing-parent"}]},
    ] {
        let staged = stage(&repo, all.clone(), true).await;
        tokens
            .update_one(doc! {"_id":token_hash(&staged)}, doc! {"$set":mutation})
            .await
            .unwrap();
        assert!(wait(&repo, LEASE, binding).await.is_err());
        assert!(tokens
            .find_one(doc! {"_id":token_hash(DERIVED)})
            .await
            .unwrap()
            .is_none());
        assert!(tokens
            .find_one(doc! {"_id":token_hash(&staged)})
            .await
            .unwrap()
            .is_some());
        tokens
            .delete_one(doc! {"_id":token_hash(&staged)})
            .await
            .unwrap();
    }
    for _ in 0..2 {
        let staged = stage(&repo, all.clone(), true).await;
        assert!(wait(&repo, LEASE, shared("wrong-scope", SOURCE))
            .await
            .is_err());
        assert!(wait(&repo, LEASE, shared("scope", "wrong-source"))
            .await
            .is_err());
        assert_eq!(
            wait(&repo, LEASE, binding).await.unwrap(),
            ViewOffer::Shared(DERIVED.into())
        );
        assert!(tokens
            .find_one(doc! {"_id":token_hash(&staged)})
            .await
            .unwrap()
            .is_none());
        let accepted = tokens
            .find_one(doc! {"_id":token_hash(DERIVED)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            accepted.get_document("owner").unwrap(),
            &doc! {"webkey":Bson::Null}
        );
        assert_eq!(
            http::root_secret(DERIVED, &[http::parent_link(&accepted)], None)
                .unwrap()
                .as_deref(),
            Some(PARENT)
        );
    }
    assert_eq!(
        tokens
            .count_documents(doc! {"parentToken":token_hash(PARENT)})
            .await
            .unwrap(),
        1
    );
    let restricted = doc! {"none":Bson::Null};
    stage(&repo, restricted.clone(), true).await;
    let ViewOffer::Shared(fresh) = wait(&repo, LEASE, binding).await.unwrap() else {
        panic!("expected shared view")
    };
    assert_ne!(fresh, DERIVED);
    let accepted = tokens
        .find_one(doc! {"_id":token_hash(&fresh)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        accepted.get_document("roleAssignment").unwrap(),
        &restricted
    );
    assert_eq!(
        http::root_secret(&fresh, &[http::parent_link(&accepted)], None)
            .unwrap()
            .as_deref(),
        Some(PARENT)
    );
    let nonce = accepted
        .get_document("rustCollectionVariant")
        .unwrap()
        .get_str("nonce")
        .unwrap();
    assert_eq!(fresh, variant_ref(SOURCE, b"webkey", nonce.as_bytes()));
    assert_ne!(
        fresh,
        variant_ref(&token_hash(SOURCE), b"webkey", nonce.as_bytes())
    );
    stage(&repo, restricted, true).await;
    assert_eq!(
        wait(&repo, LEASE, binding).await.unwrap(),
        ViewOffer::Shared(fresh.clone())
    );
    tokens
        .update_one(
            doc! {"_id":token_hash(&fresh)},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    stage(&repo, doc! {"none":Bson::Null}, true).await;
    let next = wait(&repo, LEASE, binding).await.unwrap();
    assert_ne!(next, ViewOffer::Shared(fresh));
    stage(&repo, doc! {"none":Bson::Null}, true).await;
    assert_eq!(wait(&repo, LEASE, binding).await.unwrap(), next);
    let mut current = next;
    for _ in 0..17 {
        let ViewOffer::Shared(key) = current else {
            panic!("expected bearer")
        };
        tokens
            .update_one(
                doc! {"_id":token_hash(&key)},
                doc! {"$set":{"revoked":true}},
            )
            .await
            .unwrap();
        stage(&repo, doc! {"none":Bson::Null}, true).await;
        current = wait(&repo, LEASE, binding).await.unwrap();
        assert_ne!(current, ViewOffer::Shared(key));
    }
    // Even with the same role, the narrower membrane or a non-bearer owner
    // precludes reuse. The accepted copy retains the staged requirements.
    for changes in [
        doc! {"requirements":[]},
        doc! {"owner":{"grain":{"grainId":"target"}}},
    ] {
        tokens
            .update_one(doc! {"_id":token_hash(DERIVED)}, doc! {"$set":changes})
            .await
            .unwrap();
        stage(&repo, all.clone(), true).await;
        let ViewOffer::Shared(key) = wait(&repo, LEASE, binding).await.unwrap() else {
            panic!("expected shared view")
        };
        assert_ne!(key, DERIVED);
        let accepted = tokens
            .find_one(doc! {"_id":token_hash(&key)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(accepted.get_array("requirements").unwrap().len(), 1);
        assert_eq!(
            accepted.get_document("owner").unwrap(),
            &doc! {"webkey":Bson::Null}
        );
        tokens.update_one(doc! {"_id":token_hash(DERIVED)},doc! {"$set":{"requirements":accepted.get_array("requirements").unwrap(),"owner":{"webkey":Bson::Null}}}).await.unwrap();
    }
    let staged = stage(&repo, all, false).await;
    tokens
        .update_one(
            doc! {"_id":token_hash(SOURCE)},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(wait(&repo, LEASE, binding).await.is_err());
    assert!(tokens
        .find_one(doc! {"_id":token_hash(&staged)})
        .await
        .unwrap()
        .is_some());
    tokens
        .update_one(
            doc! {"_id":token_hash(SOURCE)},
            doc! {"$unset":{"revoked":1}},
        )
        .await
        .unwrap();
    let ViewOffer::Shared(root) = wait(&repo, LEASE, binding).await.unwrap() else {
        panic!("expected shared view")
    };
    assert_ne!(root, staged);
    assert!(repo.inspect_shared_link(&root).await.unwrap().is_some());
}

#[tokio::test]
#[ignore = "owns isolated mongod replica set"]
async fn revealed_standalone_view_offer_requires_active_cookie_and_domain_mapping() {
    let (_dir, _mongo, repo) = fixture().await;
    ready(&repo).await;
    let login = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let login_key = hash(&login);
    let account = repo.authorize(&login).await.unwrap().account_id;
    let domain = "standalone.example.org";
    let mount = SharedMount {
        origin: "https://standalone.example.org",
        domain: Some(domain),
        cookie: Some("browser"),
    };
    let domains = repo.db.collection::<Document>("standaloneDomains");
    let attempts = repo.db.collection::<Document>("rustShellStandaloneLogins");
    domains
        .insert_one(doc! {"_id":domain,"token":SOURCE})
        .await
        .unwrap();
    let delegation_deadline = DateTime::now().timestamp_millis() + 25_000;
    let attempt = doc! {"_id":"attempt","cookie":hash("browser"),"tokenHash":token_hash(SOURCE),"phase":"active","origin":mount.origin,
    "loginKey":&login_key,"expires":DateTime::from_millis(delegation_deadline)};
    attempts.insert_one(attempt.clone()).await.unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    repo.db.collection::<Document>("grains").insert_one(doc! {"_id":"collection","userId":"sharer","private":true,"packageId":"pack","title":"Collection"}).await.unwrap();
    tokens.insert_many([
        doc! {"_id":token_hash(SOURCE),"grainId":"collection","accountId":"sharer","roleAssignment":{"allAccess":Bson::Null}},
        doc! {"_id":"saved","grainId":"collection","accountId":"sharer","owner":{"user":{"accountId":&account,"title":"Saved"}}}
    ]).await.unwrap();
    repo.db
        .collection::<Document>("packages")
        .insert_one(
            doc! {"_id":"pack","status":"ready","manifest":{"continueCommand":{"argv":["/app"]}}},
        )
        .await
        .unwrap();
    let view = repo
        .issue_shared_session(SOURCE, "scope", mount, Some(&login_key))
        .await
        .unwrap()
        .unwrap();
    let lease = view.lease;
    let launch = repo.app_launch(&lease, &view.origin).await.unwrap();
    assert_eq!(launch.expires, delegation_deadline);
    let proof = repo
        .session_proof(&lease, &launch, doc! {}, 0)
        .await
        .unwrap();
    let binding = ViewOfferLease::Shared {
        scope: "scope",
        webkey: SOURCE,
        login_key: Some(&login_key),
        mount,
    };
    publish(&repo, &lease, doc! {"uiView":{"tokenId":"saved"}}).await;
    assert!(wait(
        &repo,
        &lease,
        ViewOfferLease::Shared {
            scope: "scope",
            webkey: SOURCE,
            login_key: None,
            mount
        }
    )
    .await
    .is_err());
    attempts.delete_one(doc! {"_id":"attempt"}).await.unwrap();
    timeout(
        Duration::from_secs(5),
        repo.app_revoked(&lease, &launch, proof),
    )
    .await
    .unwrap();
    assert!(repo
        .session_proof(&lease, &launch, doc! {}, 0)
        .await
        .is_err());
    assert!(wait(&repo, &lease, binding).await.is_err());
    attempts.insert_one(attempt).await.unwrap();
    let guest = repo
        .issue_shared_session(SOURCE, "guest", mount, None)
        .await
        .unwrap()
        .unwrap();
    let guest_launch = repo.app_launch(&guest.lease, &guest.origin).await.unwrap();
    let guest_proof = repo
        .session_proof(&guest.lease, &guest_launch, doc! {}, 0)
        .await
        .unwrap();
    domains
        .update_one(doc! {"_id":domain}, doc! {"$set":{"token":"replacement"}})
        .await
        .unwrap();
    timeout(
        Duration::from_secs(5),
        repo.app_revoked(&guest.lease, &guest_launch, guest_proof),
    )
    .await
    .unwrap();
    assert!(repo.app_launch(&guest.lease, &guest.origin).await.is_err());
    assert!(wait(&repo, &lease, binding).await.is_err());
    domains
        .update_one(doc! {"_id":domain}, doc! {"$set":{"token":SOURCE}})
        .await
        .unwrap();
    assert_eq!(
        wait(&repo, &lease, binding).await.unwrap(),
        ViewOffer::Grain("collection".into())
    );
}
