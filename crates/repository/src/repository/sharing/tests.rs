use super::*;
use crate::repository::{hash, test_replica};
use mongodb::bson::DateTime;

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn management_preserves_independent_edits_and_revokes_grain_dependencies() {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let now = DateTime::now();
    let cookie = "a".repeat(64);
    let bob = "b".repeat(64);
    for (user, login) in [("alice", &cookie), ("bob", &bob)] {
        repo.db
            .collection::<Document>("users")
            .insert_one(doc! {"_id":user,"type":"account","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"source","when":now}]}}})
            .await
            .unwrap();
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .insert_one(doc! {"_id":hash(login),
            "accountId":user,"loginHash":"source","expires":now.timestamp_millis()+3600000})
            .await
            .unwrap();
    }
    repo.db.collection::<Document>("grains").insert_one(doc! {"_id":"g","userId":"alice","private":true,
        "identityId":"11".repeat(32),"title":"Grain","cachedViewInfo":{"roles":[{"title":"old","obsolete":true,"default":true},{"title":"reader"}]}}).await.unwrap();
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens.insert_many([
        doc! {"_id":"grant","grainId":"g","accountId":"alice","owner":{"grain":{"grainId":"consumer"}}},
        doc! {"_id":"saved","grainId":"g","accountId":"alice","owner":{"user":{"accountId":"bob","identityId":"22".repeat(32),"title":"Saved"}},"requirements":[{"tokenValid":"grant"}]},
        doc! {"_id":"link","grainId":"g","accountId":"alice","forSharing":true,"petname":"Team","roleAssignment":{"roleId":0.0}},
    ]).await.unwrap();
    let owner = repo
        .issue_account_session(&cookie, "g", "https://example.org")
        .await
        .unwrap();
    let recipient = repo
        .issue_account_session(&bob, "g", "https://example.org")
        .await
        .unwrap();
    let state = repo.sharing_state(&cookie, &owner.lease).await.unwrap();
    assert_eq!(state["defaultRole"], "none");
    assert_eq!(state["roles"][0]["obsolete"], true);
    let grant = |id| {
        state["grants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"] == id)
            .unwrap()
    };
    assert_eq!(grant("grant")["editable"], false);
    assert_eq!(grant("grant")["revocable"], true);
    assert_eq!(grant("link")["role"], "0");
    let original = grant("link")["roleVersion"].as_str().unwrap();
    let edit = |label, role| {
        repo.update_share(
            &cookie,
            &owner.lease,
            "link",
            GrantChange::Edit { label, role },
        )
    };
    assert!(repo
        .create_share(&cookie, &owner.lease, "obsolete", "0")
        .await
        .is_err());
    assert!(edit(None, Some((original, "0"))).await.is_err());
    let (rename, narrow) = tokio::join!(
        edit(Some(("Team", "Readers")), None),
        edit(None, Some((original, "1")))
    );
    rename.unwrap();
    narrow.unwrap();
    assert!(edit(Some(("Team", "Stale")), None).await.is_err());
    assert!(edit(None, Some((original, "all"))).await.is_err());
    let stored = tokens.find_one(doc! {"_id":"link"}).await.unwrap().unwrap();
    assert_eq!(stored.get_str("petname").unwrap(), "Readers");
    assert_eq!(role_key(&stored), "1");
    assert!(repo
        .keep_recipient_session(&bob, &recipient.lease, "g")
        .await
        .is_ok());
    repo.update_share(&cookie, &owner.lease, "grant", GrantChange::Revoke)
        .await
        .unwrap();
    assert!(repo
        .keep_recipient_session(&bob, &recipient.lease, "g")
        .await
        .is_err());
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn access_list_only_reads_reachable_active_edges() {
    use futures::TryStreamExt;
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens.insert_many((0..512).map(|i| doc! {"_id":format!("other{i}"),"grainId":"g","accountId":"foreign","forSharing":true})).await.unwrap();
    tokens.insert_many([
        doc! {"_id":"out","grainId":"g","accountId":"bob","owner":{"user":{"accountId":"carol"}}},
        doc! {"_id":"back","grainId":"g","accountId":"carol","owner":{"user":{"accountId":"bob"}}},
        doc! {"_id":"child","grainId":"g","parentToken":"out","owner":{"user":{"accountId":"bob"}}},
        doc! {"_id":"expired","grainId":"g","accountId":"bob","forSharing":true,"expires":DateTime::from_millis(1)},
        doc! {"_id":"historical","grainId":"g","accountId":"bob","parentToken":"other1","forSharing":true},
        doc! {"_id":"inactive-child","grainId":"g","accountId":"bob","parentToken":"expired","forSharing":true},
        doc! {"_id":"unused","grainId":"g","accountId":"bob","forSharing":true,"expiresIfUnused":DateTime::from_millis(1)},
        doc! {"_id":"cycle1","grainId":"g","accountId":"bob","forSharing":true,"parentToken":"cycle2"},
        doc! {"_id":"cycle2","grainId":"g","parentToken":"cycle1"},
    ]).await.unwrap();
    repo.db.run_command(doc! {"profile":2}).await.unwrap();
    let mut tx = repo
        .db
        .client()
        .start_session()
        .snapshot(true)
        .await
        .unwrap();
    let rows = repo
        .sharing_rows(&mut tx, "g", "bob", "owner", true)
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| string(row, "_id"))
            .collect::<HashSet<_>>(),
        HashSet::from([
            "out".into(),
            "back".into(),
            "child".into(),
            "historical".into()
        ])
    );
    assert_eq!(rows.len(), 4);
    let public = repo
        .sharing_rows(&mut tx, "g", "bob", "owner", false)
        .await
        .unwrap();
    assert_eq!(public.len(), 1);
    assert_eq!(string(&public[0], "_id"), "historical");
    repo.db.run_command(doc! {"profile":0}).await.unwrap();
    let reads: Vec<_> = repo
        .db
        .collection::<Document>("system.profile")
        .find(doc! {"command.find":"apiTokens"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(!reads.is_empty());
    for read in reads {
        let count = read
            .get_i32("docsExamined")
            .map(i64::from)
            .or_else(|_| read.get_i64("docsExamined"))
            .unwrap();
        assert!(count < 30, "unrelated issuer branch scanned: {count}");
    }
}
