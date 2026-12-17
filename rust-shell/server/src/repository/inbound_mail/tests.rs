use super::*;
use crate::repository::test_replica::fixture;

#[tokio::test]
#[ignore = "owns a disposable Mongo replica set and uses the packaged Meteor Node runtime"]
async fn inbound_queue_cross_runtime_flat_messages_and_acks() {
    use crate::sandstorm_capnp::email_capnp::email_message;
    let (_dir, _mongo, fixture_repo) = fixture().await;
    let hello = fixture_repo.db.run_command(doc! {"hello":1}).await.unwrap();
    let host = hello.get_str("me").unwrap();
    assert!(host.starts_with("127.0.0.1:"));
    let uri = format!("mongodb://{host}/inbound_mail_interop?replicaSet=fixture");
    let repo = Repository::connect(&uri, "https://example.test", "*.example.test", false, false)
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .insert_one(
            doc! {"_id":"interop-grain","userId":"interop-owner","publicId":"interop-public"},
        )
        .await
        .unwrap();

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let build = std::env::var_os("SANDSTORM_NATIVE_BUILD_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("build/dev"))
        .canonicalize()
        .unwrap();
    let node = |mode: &str| {
        let output = std::process::Command::new(build.join("bundle/bin/node"))
            .arg(root.join("tests/inbound-mail-spool-interop.mjs"))
            .args([mode, &uri, "inbound_mail_interop"])
            .env("NODE_PATH", build.join("bundle/usr/include"))
            .env("SANDSTORM_NATIVE_BUILD_DIR", &build)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "interop {mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    node("enqueue");
    let job = repo.claim_inbound_mail().await.unwrap().unwrap();
    assert_eq!(job.public_id, "interop-public");
    let bytes = repo.inbound_mail_bytes(&job).await.unwrap();
    let msg =
        capnp::serialize::read_message_from_flat_slice(&mut bytes.as_slice(), Default::default())
            .unwrap();
    let email = msg.get_root::<email_message::Reader>().unwrap();
    assert_eq!(
        email.get_subject().unwrap().to_str().unwrap(),
        "From Meteor"
    );
    assert_eq!(
        email
            .get_attachments()
            .unwrap()
            .get(0)
            .get_content()
            .unwrap(),
        &[1, 2, 3]
    );
    repo.finish_inbound_mail(&job).await.unwrap();

    let mut msg = capnp::message::Builder::new_default();
    let mut email = msg.init_root::<email_message::Builder>();
    email.set_subject("From Rust");
    let mut file = email.init_attachments(1).get(0);
    file.set_content_type("application/octet-stream");
    file.set_content_disposition("attachment; filename=\"one.bin\"");
    file.set_content(&[1, 2, 3]);
    let recipients = BTreeMap::from([(job.public_id, (job.grain_id, job.owner_id))]);
    repo.enqueue_inbound_mail(&recipients, &capnp::serialize::write_message_to_words(&msg))
        .await
        .unwrap();
    node("consume");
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
