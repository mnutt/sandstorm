use super::*;
use crate::repository::test_replica::fixture;

#[tokio::test]
#[ignore = "owns a disposable Mongo replica set"]
async fn inbound_queue_ack_retry_recovery_and_cleanup() {
    let (_dir, _mongo, repo) = fixture().await;
    let recipients = BTreeMap::from([
        ("public-a".into(), ("a".into(), "owner".into())),
        ("public-b".into(), ("b".into(), "owner".into())),
    ]);
    let encoded: Vec<u8> = (0..CHUNK + 55).map(|v| (v % 251) as u8).collect();
    repo.enqueue_inbound_mail(&recipients, &encoded)
        .await
        .unwrap();
    let first = repo.claim_inbound_mail().await.unwrap().unwrap();
    let second = repo.claim_inbound_mail().await.unwrap().unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(repo.inbound_mail_bytes(&first).await.unwrap(), encoded);
    let jobs = repo.db.collection::<Document>(JOBS);
    let chunks = repo.db.collection::<Document>(CHUNKS);
    repo.finish_inbound_mail(&first).await.unwrap();
    repo.finish_inbound_mail(&first).await.unwrap();
    repo.retry_inbound_mail(&second).await.unwrap();
    assert!(repo.claim_inbound_mail().await.unwrap().is_none());
    let due = doc! {"$set":{"nextAttempt":DateTime::from_millis(0)}};
    jobs.update_one(doc! {"_id":&second.id}, due.clone())
        .await
        .unwrap();
    let retry = repo.claim_inbound_mail().await.unwrap().unwrap();
    assert_eq!(retry.id, second.id);
    assert_eq!(retry.attempt, 2);
    // A process can disappear after delivery and before recording its acknowledgment.
    jobs.update_one(doc! {"_id":&second.id}, due).await.unwrap();
    let recovered = repo.claim_inbound_mail().await.unwrap().unwrap();
    assert!(!repo.inbound_mail_lease_current(&retry).await.unwrap());
    assert!(repo.inbound_mail_lease_current(&recovered).await.unwrap());
    repo.finish_inbound_mail(&retry).await.unwrap();
    repo.retry_inbound_mail(&retry).await.unwrap();
    assert_eq!(
        jobs.count_documents(doc! {"lease":&recovered.lease})
            .await
            .unwrap(),
        1
    );
    assert_eq!(chunks.count_documents(doc! {}).await.unwrap(), 2);
    let grains = repo.db.collection::<Document>("grains");
    grains.insert_one(doc! {"_id":&recovered.grain_id,"publicId":&recovered.public_id,"userId":"owner","trashed":DateTime::now()}).await.unwrap();
    assert_eq!(
        repo.inbound_mail_target(&recovered).await.unwrap(),
        Mailbox::Paused
    );
    grains
        .update_one(
            doc! {"_id":&recovered.grain_id},
            doc! {"$set":{"userId":"different"}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.inbound_mail_target(&recovered).await.unwrap(),
        Mailbox::Gone
    );
    repo.finish_inbound_mail(&recovered).await.unwrap();
    for name in [MESSAGES, CHUNKS, JOBS] {
        assert_eq!(
            repo.db
                .collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
#[ignore = "owns a disposable Mongo replica set"]
async fn inbound_queue_rollback_preserves_atomic_recipient_fanout() {
    let (_dir, _mongo, repo) = fixture().await;
    let recipients = (0..130)
        .map(|i| {
            (
                format!("public{i:03}"),
                (format!("grain{i}"), "owner".into()),
            )
        })
        .collect();
    // Fail in the second bulk of recipients, after the payload and the first bulk were written.
    repo.db
        .collection::<Document>(JOBS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"publicId":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    let jobs = repo.db.collection::<Document>(JOBS);
    jobs.insert_one(doc! {"publicId":"public129"})
        .await
        .unwrap();
    assert!(repo
        .enqueue_inbound_mail(&recipients, b"test")
        .await
        .is_err());
    assert_eq!(jobs.count_documents(doc! {}).await.unwrap(), 1);
    for name in [MESSAGES, CHUNKS] {
        assert_eq!(
            repo.db
                .collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    jobs.delete_one(doc! {"publicId":"public129"})
        .await
        .unwrap();
    repo.enqueue_inbound_mail(&recipients, b"test")
        .await
        .unwrap();
    assert_eq!(jobs.count_documents(doc! {}).await.unwrap(), 130);
}
