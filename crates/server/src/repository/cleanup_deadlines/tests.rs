use super::*;
use crate::repository::{test_replica, BackupState};
use std::collections::BTreeSet;

#[tokio::test]
#[ignore = "owns a disposable Mongo replica set"]
async fn cleanup_deadline_pages_isolate_bad_rows_and_preserve_equal_deadlines() {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let backups = repo.db.collection::<Document>("rustShellBackups");
    let pending = repo
        .db
        .collection::<Document>("rustShellPendingPowerboxResults");
    let cutoff = 500;
    let due = DateTime::from_millis(cutoff);
    let future = DateTime::from_millis(cutoff + 1);
    let mut backup_rows = Vec::new();
    let mut powerbox_rows = Vec::new();
    for n in 0..CLEANUP_PAGE_SIZE {
        // A full malformed page must advance even when it produces no work.
        backup_rows.push(doc! {"_id":format!("!bad{n}"), "state":"cleanup","expires":due});
        powerbox_rows.push(doc! {"_id":format!("!bad:{n}"),"checkAt":cutoff});
    }
    let mut expected_backups = BTreeSet::new();
    let mut expected_powerbox = BTreeSet::new();
    for n in 0..3 * CLEANUP_PAGE_SIZE + 5 {
        let id = format!("backup-{n:04}");
        let state = if n % 3 == 0 {
            BackupState::Cleanup
        } else {
            BackupState::Preparing
        };
        backup_rows.push(doc! {"_id":&id,"state":state,"accountId":"owner","expires":due});
        expected_backups.insert(id);
        let id = format!("provider:{n:04}");
        powerbox_rows.push(doc! {"_id":&id,"provider":"p","requester":"r","checkAt":cutoff});
        expected_powerbox.insert(id);
    }
    backup_rows
        .push(doc! {"_id":"future-expiry","state":"ready","accountId":"owner","expires":future});
    backup_rows
        .push(doc! {"_id":"unknown-state","state":"unknown","accountId":"owner","expires":due});
    backup_rows
        .push(doc! {"_id":"array-expiry","state":"ready","accountId":"owner","expires":[due]});
    powerbox_rows.push(doc! {"_id":"future","provider":"p","requester":"r","checkAt":cutoff+1});
    powerbox_rows.push(doc! {"_id":"wrong-type","provider":"p","requester":"r","checkAt":[cutoff]});
    backups.insert_many(backup_rows).await.unwrap();
    pending.insert_many(powerbox_rows).await.unwrap();

    let mut actual = BTreeSet::new();
    let mut cursor = None;
    loop {
        let page = repo
            .backup_cleanup_page(cursor.as_deref(), cutoff)
            .await
            .unwrap();
        assert!(page.jobs.len() <= CLEANUP_PAGE_SIZE);
        for id in page.jobs {
            assert!(actual.insert(id));
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(actual, expected_backups);
    assert_eq!(
        backups
            .count_documents(
                doc! {"_id":{"$in":actual.iter().collect::<Vec<_>>()},"state":"cleanup"}
            )
            .await
            .unwrap(),
        actual.len() as u64
    );
    assert_eq!(
        repo.next_backup_deadline(cutoff).await.unwrap(),
        Some(cutoff + 1)
    );

    let mut actual = BTreeSet::new();
    let mut cursor = None;
    loop {
        let page = repo
            .pending_powerbox_page(cursor.as_deref(), cutoff)
            .await
            .unwrap();
        assert!(page.jobs.len() <= CLEANUP_PAGE_SIZE);
        for id in page.jobs {
            assert!(actual.insert(id));
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(actual, expected_powerbox);
    assert_eq!(
        repo.next_powerbox_deadline(cutoff).await.unwrap(),
        Some(cutoff + 1)
    );
}
