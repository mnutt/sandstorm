use super::*;
use crate::repository::token_hash;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn trash_expiration_rechecks_cutoff_and_preserves_active_shares() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    repo.db
        .collection::<Document>("migrations")
        .insert_one(doc! {"_id":"migrations_applied","value":45})
        .await
        .unwrap();
    repo.initialize_schema(true, false).await.unwrap();
    for name in ["grains", "apiTokens"] {
        let indexes = repo
            .db
            .collection::<Document>(name)
            .list_index_names()
            .await
            .unwrap();
        assert!(indexes.iter().any(|index| index == "trashed_1"));
    }
    let cutoff = DateTime::from_millis(10000);
    let expired = DateTime::from_millis(9999);
    let fresh = DateTime::from_millis(10001);
    let grains = repo.db.collection::<Document>("grains");
    let users = repo.db.collection::<Document>("users");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let queue = repo
        .db
        .collection::<Document>("rustShellPendingGrainDeletes");

    users.insert_many([
        doc! {"_id":"owner","experiments":{"group":"A"}},
        doc! {"_id":"recipient","profile":{"name":"Recipient"},"loginCredentials":[{"id":"cred"}]},
    ]).await.unwrap();
    grains.insert_many([
        doc! {"_id":"expired","userId":"owner","lastUsed":expired,"trashed":expired,"appId":"app","size":100},
        doc! {"_id":"boundary","userId":"owner","trashed":cutoff},
        doc! {"_id":"recent","userId":"owner","trashed":fresh},
        doc! {"_id":"shared","userId":"owner"},
        doc! {"_id":"raced","userId":"owner","trashed":expired},
    ]).await.unwrap();
    // The scanner has selected "raced". Restore and then re-trash before its
    // deletion transaction executes; neither incarnation is old enough.
    grains
        .update_one(doc! {"_id":"raced"}, doc! {"$unset":{"trashed":1}})
        .await
        .unwrap();
    repo.expire_owned_grain("raced", "owner", cutoff)
        .await
        .unwrap();
    grains
        .update_one(doc! {"_id":"raced"}, doc! {"$set":{"trashed":fresh}})
        .await
        .unwrap();
    repo.expire_owned_grain("raced", "owner", cutoff)
        .await
        .unwrap();

    let mut entries: Vec<_> = (0..=BATCH)
        .map(|i| {
            doc! {
                "_id": format!("old-{i}"), "grainId":"shared", "trashed":expired,
                "owner":{"user":{"accountId":"recipient","identityId":"identity"}}
            }
        })
        .collect();
    entries.extend([
        doc! {"_id":"boundary-token","grainId":"shared","owner":{"user":{"accountId":"recipient"}},"trashed":cutoff},
        doc! {"_id":"recent-token","grainId":"shared","owner":{"user":{"accountId":"recipient"}},"trashed":fresh},
        doc! {"_id":"active-token","grainId":"shared","owner":{"user":{"accountId":"recipient","denormalizedGrainMetadata":{}}}},
        doc! {"_id":"other-owner","grainId":"expired","owner":{"user":{"accountId":"other"}}},
        doc! {"_id":"gone-account","grainId":"shared","owner":{"user":{"accountId":"gone","identityId":"missing"}},"trashed":expired},
    ]);
    tokens.insert_many(entries).await.unwrap();

    // A migrated provider may lack a durable Powerbox reconciliation row.
    let result = token_hash("pending-result");
    tokens.insert_one(doc! {"_id":&result,"grainId":"different","owner":{"clientPowerboxRequest":{"sessionId":"requester"}},"hasApiHost":true}).await.unwrap();
    let hosts = repo.db.collection::<Document>("apiHosts");
    hosts
        .insert_one(doc! {"hash2":token_hash(&result)})
        .await
        .unwrap();
    repo.db.collection::<Document>("sessions").insert_one(doc! {"_id":"provider","grainId":"expired","powerboxView":{"fulfill":{"token":"pending-result"}},"powerboxRequest":{"requestingSession":"requester"}}).await.unwrap();

    for _ in 0..2 {
        repo.expire_trashed_grains(cutoff).await.unwrap();
        repo.expire_trashed_tokens(cutoff).await.unwrap();
    }
    assert_eq!(queue.count_documents(doc! {}).await.unwrap(), 1);
    assert_eq!(
        queue
            .find_one(doc! {"_id":"expired"})
            .await
            .unwrap()
            .unwrap()
            .get_str("ownerId")
            .unwrap(),
        "owner"
    );
    assert_eq!(grains.count_documents(doc! {}).await.unwrap(), 4);
    assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 4);
    for id in [
        "boundary-token",
        "recent-token",
        "active-token",
        "other-owner",
    ] {
        assert!(tokens.find_one(doc! {"_id":id}).await.unwrap().is_some());
    }
    assert_eq!(hosts.count_documents(doc! {}).await.unwrap(), 0);
    assert_eq!(
        repo.db
            .collection::<Document>("deleteStats")
            .count_documents(doc! {"appId":"app","experiments.group":"A"})
            .await
            .unwrap(),
        1
    );
    let shared = grains
        .find_one(doc! {"_id":"shared"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shared.get_array("oldUsers").unwrap().len(), 1);
}
