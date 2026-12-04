use super::*;
use serde_json::json;

#[test]
fn offer_template_discovery_validates_paths_headers_dav_and_utf16_limit() {
    for value in [
        json!({"options":{}}),
        json!({"options":{"dav":["class with spaces"]}}),
        json!({"resources":{"relative":{"type":"text/plain","body":""}}}),
        json!({"resources":{"/status":{"type":"text/plain","language":"en\n","body":""}}}),
    ] {
        assert!(discovery_fields(&value).is_err());
    }
    let mut value = json!({"options":{"dav":["1","<https://example.org/extensions>"]},
        "resources":{"/status":{"type":"text/plain","body":""}}});
    let remaining = 4096 - value.to_string().encode_utf16().count();
    value["resources"]["/status"]["body"] = json!("é".repeat(remaining));
    assert!(discovery_fields(&value).is_ok());
    value["resources"]["/status"]["body"] = json!("é".repeat(remaining + 1));
    assert!(discovery_fields(&value).is_err());
}

#[tokio::test]
#[ignore = "owns an isolated mongod replica set"]
async fn offer_template_binds_grant_and_discovery_to_signed_in_lease() {
    let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
    let now = DateTime::now();
    let expires = now.timestamp_millis() + 60000;
    let login = "template-login";
    let lease = "ro-template";
    let db = &repo.db;
    let insert = |collection: &'static str, row| async move {
        db.collection::<Document>(collection).insert_one(row).await
    };
    insert(
        "users",
        doc! {"_id":"owner","loginCredentials":[], "services":{"resume":{
        "loginTokens":[{"hashedToken":"source","when":now}]}}},
    )
    .await
    .unwrap();
    insert(
        "rustShellLinkedSessions",
        doc! {"_id":hash(login),"accountId":"owner",
        "expires":expires,"loginHash":"source"},
    )
    .await
    .unwrap();
    insert(
        "grains",
        doc! {"_id":"grain","userId":"owner","identityId":"identity","private":true},
    )
    .await
    .unwrap();
    insert(
        "sessions",
        doc! {"_id":lease,"grainId":"grain","userId":"owner","identityId":"identity",
        "rustOwnerLogin":hash(login),"rustShellSession":true,"rustShellLeaseExpires":expires},
    )
    .await
    .unwrap();
    let role = json!({"roleId":1,"addPermissions":[true],"removePermissions":[false,true]});
    let options = json!({"roleAssignment":role,"petname":"client","forSharing":false,"unauthenticated":{
        "resources":{"/a.b.c?$x=$y":{"type":"text/plain","language":"fr","body":"bonjour"}},
        "options":{"dav":["1","calendar-access"]}}});
    let (secret, host) = repo
        .issue_template_grant(login, lease, &options)
        .await
        .unwrap();
    let hash2 = hash(&format!("x{secret}"));
    let host_id = &hash2[..32];
    assert_eq!(host, format!("api-{host_id}.example.org"));
    let id = token_hash(&secret);
    let grant = repo
        .find("apiTokens", doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.get_str("grainId").unwrap(), "grain");
    assert_eq!(grant.get_str("accountId").unwrap(), "owner");
    assert_eq!(
        grant.get_document("roleAssignment").unwrap(),
        &serialize_to_document(&role).unwrap()
    );
    assert!(!grant.get_bool("forSharing").unwrap());
    assert!(grant.get_bool("hasApiHost").unwrap());
    assert_eq!(
        grant
            .get_datetime("expiresIfUnused")
            .unwrap()
            .timestamp_millis()
            - grant.get_datetime("created").unwrap().timestamp_millis(),
        300_000
    );
    assert!(repo
        .find("apiHosts", doc! {"_id":host_id, "hash2":token_hash(&id)})
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        repo.api_host_dav(host_id).await.unwrap().unwrap(),
        ["1", "calendar-access"]
    );
    assert_eq!(
        repo.api_host_resource(host_id, "/a.b.c?$x=$y")
            .await
            .unwrap()
            .unwrap()
            .body,
        Bson::from("bonjour")
    );

    // Dropping the RPC result before disclosure retracts the committed pair.
    tokio::task::LocalSet::new()
        .run_until(async {
            let rendering = std::sync::Arc::new(tokio::sync::Mutex::new(()));
            let pending = crate::template::issue(
                repo.clone(),
                login.into(),
                lease.into(),
                options.clone(),
                rendering.clone().try_lock_owned().unwrap(),
            )
            .await
            .unwrap();
            assert!(rendering.try_lock().is_err());
            let abandoned = token_hash(&pending.token);
            drop(pending);
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while repo
                    .find("apiTokens", doc! {"_id":&abandoned})
                    .await
                    .unwrap()
                    .is_some()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(repo
                .find("apiHosts", doc! {"hash2":token_hash(&abandoned)})
                .await
                .unwrap()
                .is_none());
        })
        .await;

    // The second insert fails after the host insert; neither record can escape the transaction.
    repo.db
        .run_command(doc! {"createIndexes":"apiTokens", "indexes":[
        {"key":{"petname":1},"name":"fixture_label","unique":true}]})
        .await
        .unwrap();
    assert!(repo
        .issue_template_grant(login, lease, &options)
        .await
        .is_err());
    let plain = json!({"petname":"guest","forSharing":true,"roleAssignment":{"allAccess":null}});
    let (secret, _) = repo
        .issue_template_grant(login, lease, &plain)
        .await
        .unwrap();
    let grant = repo
        .find("apiTokens", doc! {"_id":token_hash(&secret)})
        .await
        .unwrap()
        .unwrap();
    assert!(grant.get_bool("forSharing").unwrap());
    assert!(!grant.contains_key("hasApiHost"));
    // A second valid login for the same account cannot mint through the original lease.
    insert(
        "rustShellLinkedSessions",
        doc! {"_id":hash("another-login"),"accountId":"owner",
        "expires":expires,"loginHash":"source"},
    )
    .await
    .unwrap();
    assert_eq!(
        repo.issue_template_grant("another-login", lease, &options)
            .await,
        Err(Error::GrainUnavailable)
    );
    repo.db
        .collection::<Document>("sessions")
        .delete_one(doc! {"_id":lease})
        .await
        .unwrap();
    assert_eq!(
        repo.issue_template_grant(login, lease, &options).await,
        Err(Error::GrainUnavailable)
    );
    assert_eq!(
        repo.db
            .collection::<Document>("apiHosts")
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repo.db
            .collection::<Document>("apiTokens")
            .count_documents(doc! {})
            .await
            .unwrap(),
        2
    );

    repo.expire_unused_offer_grants().await.unwrap();
    assert!(repo.api_host_dav(host_id).await.unwrap().is_some());
    repo.db
        .collection::<Document>("apiTokens")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"expiresIfUnused":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    repo.expire_unused_offer_grants().await.unwrap();
    assert!(repo
        .find("apiTokens", doc! {"_id":id})
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .api_host_resource(host_id, "/a.b.c?$x=$y")
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .find("apiTokens", doc! {"_id":token_hash(&secret)})
        .await
        .unwrap()
        .is_some());
}
