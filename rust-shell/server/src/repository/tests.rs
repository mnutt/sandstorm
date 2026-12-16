//! Exercises the adapter against a disposable replica set. Never accepts a URI
//! for an existing database: the test owns both the process and all its data.
#[path = "admin_appsnet_mongo.rs"]
mod admin_appsnet_mongo;

use super::*;
use mongodb::bson::{Bson, DateTime};
use std::{
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn deferred_refresh_checks_the_current_destination_policy_before_post() {
    let (_dir, _mongo, repo) = super::test_replica::fixture().await;
    let settings = repo.db.collection::<Document>("settings");
    settings
        .update_one(doc! {"_id":"ipBlacklist"}, doc! {"$set":{"value":""}})
        .upsert(true)
        .await
        .unwrap();
    crate::app_services::http::tests::deferred_refresh_checks_policy(&repo, async {
        settings
            .update_one(
                doc! {"_id":"ipBlacklist"},
                doc! {"$set":{"value":"127.0.0.0/8"}},
            )
            .await
            .unwrap();
    })
    .await;
}

struct Mongo {
    process: Child,
    directory: PathBuf,
}
impl Drop for Mongo {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

// Exercise the same WebSocket admission paths as a packaged shell,
// with a real repository and no configured Meteor socket.
pub(super) async fn session_without_bridge(
    repo: Arc<Repository>,
    token: &str,
    name: &str,
) -> crate::session::Session {
    use axum::{http::header, routing::get, Router};
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let origin = format!("https://{host}");
    let main = "https://main.test";
    let (sockets, mut connections) = tokio::sync::mpsc::channel(1);
    let state = crate::AppState {
        auth: crate::auth::Auth {
            github: crate::oauth::Service::new(main, crate::oauth::Provider::Github),
            google: crate::oauth::Service::new(main, crate::oauth::Provider::Google),
            oidc: crate::oauth::Service::new(main, crate::oauth::Provider::Oidc),
            origin: origin.clone(),
            main_url: main.into(),
            main_origin: main.into(),
            file_jobs: Default::default(),
            backend: None,
            bridge: None,
            repository: Some(repo),
            allow_dev_accounts: false,
        },
        origin: origin.clone(),
        host: host.clone(),
        ui_build: None,
        sockets,
        backup_dir: None,
        package_uploads: tokio::sync::mpsc::channel(crate::package_install::UPLOAD_QUEUE).0,
    };
    let router = Router::new()
        .route("/rpc", get(crate::upgrade))
        .with_state(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let cookie = format!("__Host-sandstorm-rust-session={token}");
    let request = |cookie: Option<&str>| {
        let mut req = format!("ws://{host}/rpc").into_client_request().unwrap();
        req.headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
        if let Some(cookie) = cookie {
            req.headers_mut()
                .insert(header::COOKIE, cookie.parse().unwrap());
        }
        req
    };
    for invalid in [None, Some("__Host-sandstorm-rust-session=invalid")] {
        let (mut socket, _) = tokio_tungstenite::connect_async(request(invalid))
            .await
            .unwrap();
        let hello = socket.next().await.unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
        assert_eq!(value["account"], serde_json::Value::Null);
        assert_eq!(value["fixture"], false);
        // Only public settings can flow to a signed-out socket. Sending an RPC
        // frame must close it without reaching the capability server.
        assert!(value.get("configuration").is_some());
        socket
            .send(tokio_tungstenite::tungstenite::Message::Binary(
                vec![0; 8].into(),
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let message = socket.next().await.unwrap().unwrap();
                if message.is_close() {
                    break;
                }
                assert!(message.is_text());
            }
        })
        .await
        .unwrap();

        assert!(connections.try_recv().is_err());
    }
    let (mut socket, _) = tokio_tungstenite::connect_async(request(Some(&cookie)))
        .await
        .unwrap();
    let hello = socket.next().await.unwrap().unwrap();
    let value: serde_json::Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
    assert_eq!(value["fixture"], false);
    assert_eq!(value["account"]["name"], name);
    let (_, session, _) = connections.recv().await.unwrap();
    server.abort();
    session.expect("authenticated RPC bootstrap")
}

async fn exercise_standalone_schema(port: u16) {
    let repo = Repository::connect(
        &format!("mongodb://127.0.0.1:{port}/fresh?replicaSet=test"),
        "https://example.test",
        "*.example.test",
        false,
        false,
    )
    .await
    .unwrap();
    let col = |name| repo.db.collection::<Document>(name);
    assert!(repo.ip_blacklist().await.unwrap().contains("127.0.0.0/8"));
    repo.initialize_schema(false, false).await.unwrap();
    assert!(repo.ip_blacklist().await.unwrap().contains("127.0.0.0/8"));
    assert_eq!(
        repo.find("settings", doc! {"_id":"serverTitle"})
            .await
            .unwrap()
            .unwrap()
            .get_str("value")
            .unwrap(),
        "example.test"
    );
    assert_eq!(
        repo.find("settings", doc! {"_id":"preinstalledApps"})
            .await
            .unwrap()
            .unwrap()
            .get_array("value")
            .unwrap()
            .len(),
        5
    );
    col("settings")
        .update_one(
            doc! {"_id":"serverTitle"},
            doc! {"$set":{"value":"My server"}},
        )
        .await
        .unwrap();
    col("users")
        .insert_one(
            doc! {"_id":"a","loginCredentials":[{"id":"credential"}],"dailySentMailCount":7},
        )
        .await
        .unwrap();
    assert!(col("users")
        .insert_one(doc! {"_id":"b","loginCredentials":[{"id":"credential"}]})
        .await
        .is_err());
    col("apiTokens")
        .insert_one(doc! {"_id":"revoked","revoked":true,"hasApiHost":true})
        .await
        .unwrap();
    col("apiHosts")
        .insert_one(doc! {"_id":"dav","hash2":token_hash("revoked")})
        .await
        .unwrap();
    let marker = doc! {"_id":"migrations_applied"};
    let settings = col("settings");
    let market = doc! {"_id":"appMarketUrl"};
    let index = doc! {"_id":"appIndexUrl"};
    let default_url = "https://apps.sandstorm.org";
    let custom_url = "https://custom.example.test";
    for key in [&market, &index] {
        let row = settings.find_one(key.clone()).await.unwrap().unwrap();
        assert_eq!(row.get_str("value").unwrap(), default_url);
    }
    for (version, market_url, index_url, expected_market, expected_index) in [
        (
            42,
            "https://apps.sandstorm.io",
            custom_url,
            default_url,
            custom_url,
        ),
        (
            42,
            custom_url,
            "https://app-index.sandstorm.io",
            custom_url,
            default_url,
        ),
        // An installation on dev already applied 43. Do not replay it.
        (
            43,
            "https://apps.sandstorm.io",
            default_url,
            "https://apps.sandstorm.io",
            default_url,
        ),
    ] {
        for (key, value) in [(&market, market_url), (&index, index_url)] {
            settings
                .update_one(key.clone(), doc! {"$set":{"value":value}})
                .await
                .unwrap();
        }
        col("users")
            .update_one(doc! {"_id":"a"}, doc! {"$unset":{"dailySentMailDay":""}})
            .await
            .unwrap();
        col("migrations")
            .update_one(marker.clone(), doc! {"$set":{"value":version}})
            .await
            .unwrap();
        repo.initialize_schema(false, false).await.unwrap();
        for (key, expected) in [(&market, expected_market), (&index, expected_index)] {
            let row = settings.find_one(key.clone()).await.unwrap().unwrap();
            assert_eq!(row.get_str("value").unwrap(), expected);
        }
        let applied = col("migrations")
            .find_one(marker.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(applied.get_i32("value").unwrap(), 45);
    }
    repo.initialize_schema(false, false).await.unwrap();
    let user = repo.find("users", doc! {"_id":"a"}).await.unwrap().unwrap();
    assert_eq!(user.get_i32("dailySentMailCount").unwrap(), 7);
    assert!(user.get_datetime("dailySentMailDay").is_ok());
    assert!(repo
        .find("apiHosts", doc! {"_id":"dav"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("revoked")
        .unwrap());
    assert_eq!(
        repo.find("settings", doc! {"_id":"serverTitle"})
            .await
            .unwrap()
            .unwrap()
            .get_str("value")
            .unwrap(),
        "My server"
    );
    for unsupported in [41, 46] {
        let marker = doc! {"_id":"migrations_applied"};
        col("migrations")
            .update_one(marker.clone(), doc! {"$set":{"value":unsupported}})
            .await
            .unwrap();
        assert!(repo.initialize_schema(false, false).await.is_err());
        assert_eq!(
            col("migrations")
                .find_one(marker)
                .await
                .unwrap()
                .unwrap()
                .get_i32("value")
                .unwrap(),
            unsupported
        );
    }
    col("migrations").delete_many(doc! {}).await.unwrap();
    assert!(repo.initialize_schema(false, false).await.is_err());
    assert_eq!(col("migrations").count_documents(doc! {}).await.unwrap(), 0);
}

#[tokio::test]
#[ignore = "requires bundled mongod7; run make -C rust-shell test-mongo"]
async fn native_reads_and_session_revocation_without_meteor() {
    // The Tokio test wrapper pins its top-level future on the test thread's
    // stack. Keep the long-lived state of this integration fixture on the heap.
    Box::pin(exercise_native_repository()).await;
}

async fn exercise_native_repository() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let directory = std::env::temp_dir().join(format!("rust-shell-mongo-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    drop(listener);
    let start = || {
        Command::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../build/dev/bundle/bin/mongod7"
        ))
        .args([
            "--setParameter",
            "enableTestCommands=1",
            "--bind_ip",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--replSet",
            "test",
        ])
        .arg("--dbpath")
        .arg(&directory)
        .arg("--logpath")
        .arg(directory.join("mongo.log"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
    };
    let mut mongo = Mongo {
        process: start(),
        directory: directory.clone(),
    };
    let direct = Client::with_uri_str(format!(
        "mongodb://127.0.0.1:{port}/?directConnection=true&serverSelectionTimeoutMS=1000"
    ))
    .await
    .unwrap();
    let admin = direct.database("admin");
    tokio::time::timeout(Duration::from_secs(20), async {
        while admin.run_command(doc! {"ping":1}).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    admin.run_command(doc!{"replSetInitiate":{"_id":"test","members":[{"_id":0,"host":format!("127.0.0.1:{port}")}]}}).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let hello = admin.run_command(doc! {"hello":1}).await.unwrap();
            if hello.get_bool("isWritablePrimary").unwrap_or(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    Box::pin(admin_appsnet_mongo::exercise(port)).await;
    exercise_standalone_schema(port).await;
    let repo = Repository::connect(
        &format!("mongodb://127.0.0.1:{port}/meteor?replicaSet=test"),
        "https://example.test",
        "*.example.test",
        true,
        false,
    )
    .await
    .unwrap();
    let mut ready = repo.changes.subscribe();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ready.borrow_and_update().ready {
            ready.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let collection = |name| repo.db.collection::<Document>(name);
    // The isolated package/index fixtures listen on loopback, as in an IS_TESTING installation.
    collection("settings")
        .insert_one(doc! {"_id":"ipBlacklist","value":"192.168.0.0/16"})
        .await
        .unwrap();
    let now = DateTime::now();
    let cookie = "a".repeat(64);
    collection("users").insert_one(doc!{"_id":"alice","type":"account","signupKey":"test-invite","profile":{"name":"Alice","handle":"alice","pronoun":"female"},
        "loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}}).await.unwrap();
    collection("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&cookie),"accountId":"alice","loginHash":"login","expires":now.timestamp_millis()+3_600_000}).await.unwrap();
    collection("packages").insert_one(doc!{"_id":"pkg","appId":"app","manifest":{"appTitle":{"defaultText":"Test app"},
        "metadata":{"shortDescription":{"defaultText":"Description"},"icons":{"appGrid":{"svg":"<svg/>"}}}}}).await.unwrap();
    collection("userActions").insert_many([
        doc!{"_id":"action","userId":"alice","appId":"app","packageId":"pkg","title":{"defaultText":"New Test"},"appTitle":{"defaultText":"Test app"}},
        doc!{"_id":"private-action","userId":"bob","appId":"app"},
    ]).await.unwrap();
    collection("grains").insert_many([
        doc!{"_id":"owned","userId":"alice","appId":"app","packageId":"pkg","title":"Owned [literal]","lastUsed":now},
        doc!{"_id":"shared","userId":"bob","appId":"app","title":"Owner title","lastUsed":now},
        doc!{"_id":"private","userId":"bob","appId":"app","title":"Private","lastUsed":now},
        doc!{"_id":"trash","userId":"alice","appId":"app","title":"Trash","trashed":now},
    ]).await.unwrap();
    let metadata =
        doc! {"appId":"app","appTitle":{"defaultText":"Test app"},"icon":{"svg":"<svg/>"}};
    collection("apiTokens").insert_many([
        doc!{"_id":"share1","grainId":"shared","created":now,"owner":{"user":{"accountId":"alice","title":"Personal title","upstreamTitle":"New owner title","renamed":true,"denormalizedGrainMetadata":&metadata}}},
        doc!{"_id":"share2","grainId":"shared","created":now,"owner":{"user":{"accountId":"alice","title":"Duplicate","denormalizedGrainMetadata":&metadata}}},
        doc!{"_id":"self","grainId":"owned","created":now,"owner":{"user":{"accountId":"alice","title":"Self-share","denormalizedGrainMetadata":&metadata}}},
    ]).await.unwrap();
    collection("notifications").insert_many([
        doc!{"_id":"notice","userId":"alice","grainId":"owned","timestamp":now,"isUnread":true,"path":"../private"},
        doc!{"_id":"other-notice","userId":"bob","timestamp":now,"isUnread":true},
    ]).await.unwrap();
    // No Meteor process or bridge socket exists in this test.
    let session = session_without_bridge(repo.clone(), &cookie, "Alice").await;
    let primary_mount = SharedMount {
        origin: &session.origin,
        domain: None,
        cookie: None,
    };
    assert_eq!(
        session
            .call("openGrain", serde_json::json!({}))
            .await
            .unwrap_err()
            .0,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    collection("grains")
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$set":{"identityId":"ab".repeat(32)}},
        )
        .await
        .unwrap();
    collection("plans")
        .insert_one(doc! {"_id":"free", "grains":100, "storage":1_000_000})
        .await
        .unwrap();
    collection("packages")
        .update_one(
            doc! {"_id":"pkg"},
            doc! {"$set":{
                "status":"ready","manifest.continueCommand":{"argv":["/app"],"environ":[]}
            }},
        )
        .await
        .unwrap();
    let issued = repo
        .issue_account_session(&cookie, "owned", &session.origin)
        .await
        .unwrap();
    let reopened = futures::future::join_all(
        (0..4).map(|_| repo.issue_account_session(&cookie, "owned", &session.origin)),
    )
    .await;
    for result in reopened {
        repo.discard_account_session(&result.unwrap().lease)
            .await
            .unwrap();
    }
    let launch = Box::pin(repo.app_launch(&issued.lease, &issued.origin))
        .await
        .unwrap();
    assert_eq!(launch.start.grain, "owned");
    assert_eq!(launch.start.command.argv, ["/app"]);
    Box::pin(check_api_token_keepalive(&repo)).await;
    Box::pin(check_powerbox_webkeys(&repo, &cookie, &issued.lease)).await;
    Box::pin(check_direct_view(&repo, &cookie, &issued.lease)).await;
    Box::pin(check_provider_leases(
        &repo,
        &cookie,
        &session.origin,
        &issued,
    ))
    .await;
    Box::pin(check_powerbox_publication(&repo, &issued.lease, &launch)).await;
    let owner_proof = Box::pin(repo.session_proof(&issued.lease, &launch, doc! {}, 0))
        .await
        .unwrap();
    let owner_launch = launch;
    assert!(
        Box::pin(repo.app_launch(&issued.lease, "https://wrong.example.test"))
            .await
            .is_err()
    );
    repo.keep_owner_session(&cookie, &issued.lease, "owned")
        .await
        .unwrap();
    let attempt = repo
        .begin_browser_open(&issued.lease, &issued.origin)
        .await
        .unwrap();
    repo.finish_browser_open(&issued.lease, &attempt, Ok(()))
        .await
        .unwrap();
    repo.session_response(&issued.lease, None).await.unwrap();
    let sessions = collection("sessions");
    // Meteor writes numeric millisecond deadlines as doubles.
    let guest_id = "shared-readiness-session";
    sessions.insert_one(doc! {"_id":guest_id,"rustShellSession":true,"hashedToken":"guest-hash",
        "hasLoaded":false,"rustShellLeaseExpires":(DateTime::now().timestamp_millis()+45000) as f64})
        .await.unwrap();
    assert!(repo
        .session_response(guest_id, Some("different-hash"))
        .await
        .is_err());
    repo.discard_shared_session(guest_id, "different-hash")
        .await
        .unwrap();
    let (response, _) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(3),
            repo.session_response(guest_id, Some("guest-hash"))
        ),
        async {
            sessions
                .update_one(doc! {"_id":guest_id}, doc! {"$set":{"hasLoaded":true}})
                .await
                .unwrap();
        }
    );
    response.unwrap().unwrap();
    sessions
        .update_one(
            doc! {"_id":guest_id},
            doc! {"$set":{"rustShellLeaseExpires":0}},
        )
        .await
        .unwrap();
    assert!(repo
        .session_response(guest_id, Some("guest-hash"))
        .await
        .is_err());
    repo.discard_shared_session(guest_id, "guest-hash")
        .await
        .unwrap();
    assert!(sessions
        .find_one(doc! {"_id":guest_id})
        .await
        .unwrap()
        .is_none());
    let issued = issued.lease;
    let row = collection("sessions")
        .find_one(doc! {"_id":&issued})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("identityId").unwrap(), "ab".repeat(32));
    assert_eq!(row.get_str("userId").unwrap(), "alice");
    assert_eq!(row.get_str("hostId").unwrap(), &hash(&issued)[..32]);
    assert_eq!(
        row.get_str("tabId").unwrap(),
        &hash(&format!("tab:{issued}"))[..32]
    );
    assert_eq!(row.get_str("parentOrigin").unwrap(), session.origin);
    assert!(row.get_bool("hasLoaded").unwrap());
    collection("grains")
        .update_one(doc! {"_id":"owned"}, doc! {"$set":{"private":true,"cachedViewInfo.roles":[{"title":{"defaultText":"Writer"},"default":true}]}})
        .await
        .unwrap();
    collection("users")
        .insert_one(doc! {"_id":"sharing-recipient","profile":{"name":"Bob","picture":"avatar"}})
        .await
        .unwrap();
    let tokens = collection("apiTokens");
    tokens.insert_many([
        doc!{"_id":"access-root","grainId":"owned","accountId":"alice","forSharing":true,"roleAssignment":{"roleId":0},"owner":{"webkey":null}},
        doc!{"_id":"access-person","grainId":"owned","parentToken":"access-root","roleAssignment":{"removePermissions":[true]},"owner":{"user":{"accountId":"sharing-recipient"}}},
        doc!{"_id":"access-app","grainId":"owned","accountId":"sharing-recipient","owner":{"grain":{"grainId":"dest"}}},
        doc!{"_id":"access-object","grainId":"owned","accountId":"alice","objectId":"secret","owner":{"user":{"accountId":"sharing-recipient"}}},
        doc!{"_id":"access-other","grainId":"owned","accountId":"unrelated","forSharing":true},
        doc!{"_id":"access-revoked","grainId":"owned","accountId":"alice","forSharing":true,"revoked":true},
        doc!{"_id":"access-orphan","grainId":"owned","parentToken":"access-revoked","forSharing":true},
    ]).await.unwrap();
    assert!(matches!(
        Box::pin(repo.create_share(&cookie, &issued, "invalid", "1")).await,
        Err(Error::Invalid(_))
    ));
    let secret = Box::pin(repo.create_share(&cookie, &issued, "  Created natively  ", "0"))
        .await
        .unwrap();
    let record = tokens
        .find_one(doc! {"_id":token_hash(&secret)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.get_str("petname").unwrap(), "Created natively");
    assert_eq!(record.get_str("grainId").unwrap(), "owned");
    assert_eq!(record.get_str("accountId").unwrap(), "alice");
    assert_eq!(record.get_document("owner").unwrap(), &doc! {"webkey":null});
    assert_eq!(
        record.get_document("roleAssignment").unwrap(),
        &doc! {"roleId":0i64}
    );
    assert!(record.get_bool("forSharing").unwrap());
    let link = doc! {"_id":token_hash(&secret)};
    assert!(
        repo.inspect_shared_link(&secret)
            .await
            .unwrap()
            .unwrap()
            .guests_allowed
    );
    tokens
        .update_one(link.clone(), doc! {"$set":{"forSharing":false}})
        .await
        .unwrap();
    assert!(
        !repo
            .inspect_shared_link(&secret)
            .await
            .unwrap()
            .unwrap()
            .can_save
    );
    assert!(matches!(
        repo.save_shared_grain(&cookie, &secret).await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(link.clone(), doc! {"$set":{"forSharing":true}})
        .await
        .unwrap();
    let late_id = Box::pin(crate::shared::check_disconnect_during_open(
        repo.clone(),
        &secret,
        &session.origin,
    ))
    .await;
    assert!(sessions
        .find_one(doc! {"_id":late_id})
        .await
        .unwrap()
        .is_none());
    let scope = "b".repeat(64);
    let guest_repo = Repository::connect(
        &format!("mongodb://127.0.0.1:{port}/meteor?replicaSet=test"),
        "https://example.test",
        "*.example.test",
        false,
        false,
    )
    .await
    .unwrap();
    exercise_grain_size(&guest_repo).await;
    let settings = collection("settings");
    settings
        .insert_one(doc! {"_id":"organizationSettings","value":{"disallowGuests":true}})
        .await
        .unwrap();
    assert!(
        !repo
            .inspect_shared_link(&secret)
            .await
            .unwrap()
            .unwrap()
            .guests_allowed
    );
    assert!(matches!(
        guest_repo
            .issue_shared_session(&secret, &scope, primary_mount, None)
            .await,
        Err(Error::GuestAccessDisabled)
    ));
    assert!(sessions
        .find_one(doc! {"rustSharedScope":&scope})
        .await
        .unwrap()
        .is_none());
    let visitor_login = "f".repeat(64);
    let visitor_identity = "cd".repeat(32);
    collection("users")
        .insert_one(doc! {
            "_id":"revealed-visitor","type":"account","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"visitor-source","when":now}]}}
        })
        .await
        .unwrap();
    collection("rustShellLinkedSessions")
        .insert_one(doc! {
            "_id":hash(&visitor_login),"accountId":"revealed-visitor","loginHash":"visitor-source",
            "expires":now.timestamp_millis()+3_600_000
        })
        .await
        .unwrap();
    tokens
        .insert_one(doc! {
            "_id":"old-visitor-token","grainId":"owned","revoked":true,
            "owner":{"user":{"accountId":"revealed-visitor","identityId":&visitor_identity}}
        })
        .await
        .unwrap();
    Box::pin(exercise_standalone_login(
        &guest_repo,
        &secret,
        &visitor_login,
    ))
    .await;
    let revealed = guest_repo
        .issue_shared_session(&secret, &scope, primary_mount, Some(&hash(&visitor_login)))
        .await
        .unwrap()
        .unwrap();
    let launch = Box::pin(guest_repo.app_launch(&revealed.lease, &revealed.origin))
        .await
        .unwrap();
    assert_eq!(
        launch.session_identity().unwrap().template,
        doc! {
            "frontendRef":{"identity":"revealed-visitor"},
            "requirements":[{"permissionsHeld":{"accountId":"revealed-visitor","grainId":"owned"}},
                            {"permissionsHeld":{"tokenId":token_hash(&secret),"grainId":"owned"}}]
        }
    );
    let row = sessions
        .find_one(doc! {"_id":&revealed.lease})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("userId").unwrap(), "revealed-visitor");
    assert_eq!(row.get_str("identityId").unwrap(), visitor_identity);
    assert_eq!(row.get_str("hashedToken").unwrap(), token_hash(&secret));
    assert_eq!(
        row.get_str("rustSharedLogin").unwrap(),
        hash(&visitor_login)
    );
    assert!(matches!(
        guest_repo
            .try_renew_shared_session(
                &revealed.lease,
                &scope,
                &token_hash(&secret),
                Some(&hash(&cookie))
            )
            .await,
        Err(Error::SharedLinkUnavailable)
    ));
    guest_repo
        .try_renew_shared_session(
            &revealed.lease,
            &scope,
            &token_hash(&secret),
            Some(&hash(&visitor_login)),
        )
        .await
        .unwrap();
    guest_repo.revoke(&visitor_login).await.unwrap();
    assert!(sessions
        .find_one(doc! {"_id":&revealed.lease})
        .await
        .unwrap()
        .is_none());
    tokens
        .delete_one(doc! {"_id":"old-visitor-token"})
        .await
        .unwrap();
    settings
        .delete_one(doc! {"_id":"organizationSettings"})
        .await
        .unwrap();
    let users = collection("users");
    users
        .insert_one(doc! {"_id":"sharing-referrer"})
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"referredBy":"sharing-referrer"}},
        )
        .await
        .unwrap();
    Box::pin(exercise_recipient_link(&repo, &session.origin)).await;
    let guest = guest_repo
        .issue_shared_session(&secret, &scope, primary_mount, None)
        .await
        .unwrap()
        .unwrap();
    assert!(users
        .find_one(doc! {"_id":"alice","referredBy":"sharing-referrer"})
        .await
        .unwrap()
        .is_some());
    settings
        .insert_one(doc! {"_id":"organizationSettings","value":{"disallowGuests":true}})
        .await
        .unwrap();
    assert!(matches!(
        repo.issue_shared_session(&secret, &scope, primary_mount, None)
            .await,
        Err(Error::GuestAccessDisabled)
    ));
    assert!(users
        .find_one(doc! {"_id":"alice","referredBy":"sharing-referrer"})
        .await
        .unwrap()
        .is_some());
    settings
        .delete_one(doc! {"_id":"organizationSettings"})
        .await
        .unwrap();
    // A failed credit write must leave both the pending referral and session count intact.
    users
        .update_one(
            doc! {"_id":"sharing-referrer"},
            doc! {"$set":{"referredAccountIds":"invalid"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.issue_shared_session(&secret, "rollback-scope", primary_mount, None)
            .await,
        Err(Error::Storage(_))
    ));
    assert!(sessions
        .find_one(doc! {"rustSharedScope":"rollback-scope"})
        .await
        .unwrap()
        .is_none());
    assert!(users
        .find_one(doc! {"_id":"alice","referredBy":"sharing-referrer"})
        .await
        .unwrap()
        .is_some());
    users
        .update_one(
            doc! {"_id":"sharing-referrer"},
            doc! {"$unset":{"referredAccountIds":1}},
        )
        .await
        .unwrap();
    for result in futures::future::join_all(
        (0..4).map(|_| repo.issue_shared_session(&secret, &scope, primary_mount, None)),
    )
    .await
    {
        let view = result.unwrap().unwrap();
        repo.discard_shared_session(&view.lease, &token_hash(&secret))
            .await
            .unwrap();
    }
    assert!(users.find_one(doc! {"_id":"alice","referredBy":{"$exists":false},"referredByComplete":"sharing-referrer","referredCompleteDate":{"$type":"date"}}).await.unwrap().is_some());
    assert!(users
        .find_one(doc! {"_id":"sharing-referrer","referredAccountIds":["alice"]})
        .await
        .unwrap()
        .is_some());
    users
        .delete_one(doc! {"_id":"sharing-referrer"})
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$unset":{"referredByComplete":1,"referredCompleteDate":1}},
        )
        .await
        .unwrap();
    let row = sessions
        .find_one(doc! {"_id":&guest.lease,"rustSharedScope":&scope})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("hashedToken").unwrap(), token_hash(&secret));
    assert_eq!(row.get_str("parentOrigin").unwrap(), session.origin);
    assert!(!row.contains_key("userId") && !row.contains_key("identityId"));
    let guest_hash = token_hash(&secret);
    let renew = || guest_repo.try_renew_shared_session(&guest.lease, &scope, &guest_hash, None);
    assert!(matches!(
        guest_repo
            .try_renew_shared_session(&guest.lease, "wrong-scope", &guest_hash, None)
            .await,
        Err(Error::SharedLinkUnavailable)
    ));
    assert_eq!(renew().await.unwrap(), SharedRenewal::Renewed);
    let renewed = sessions
        .find_one(doc! {"_id":&guest.lease})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        renewed
            .get_datetime("rustNativeExpiresAt")
            .unwrap()
            .timestamp_millis(),
        renewed.get_i64("rustShellLeaseExpires").unwrap()
    );
    let used = renewed.get_i64("timestamp").unwrap();
    assert_eq!(
        renewed.get_i64("rustShellLeaseExpires").unwrap(),
        used + 45000
    );
    assert!(collection("grains")
        .find_one(doc! {"_id":"owned","lastUsed":{"$gte":DateTime::from_millis(used)}})
        .await
        .unwrap()
        .is_some());
    settings
        .insert_one(doc! {"_id":"quotaEnabled","value":true})
        .await
        .unwrap();
    assert_eq!(
        renew().await.unwrap(),
        SharedRenewal::RefreshStorage("alice".into())
    );
    guest_repo
        .record_storage_usage("alice", 9_000_000_000)
        .await
        .unwrap();
    let users = collection("users");
    assert!(users
        .find_one(doc! {"_id":"alice","storageUsage":9_000_000_000i64})
        .await
        .unwrap()
        .is_some());
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$unset":{"storageUsage":1}})
        .await
        .unwrap();
    settings
        .delete_one(doc! {"_id":"quotaEnabled"})
        .await
        .unwrap();
    settings
        .insert_one(doc! {"_id":"organizationSettings","value":{"disallowGuests":true}})
        .await
        .unwrap();
    assert!(matches!(renew().await, Err(Error::GuestAccessDisabled)));
    settings
        .delete_one(doc! {"_id":"organizationSettings"})
        .await
        .unwrap();
    tokens
        .update_one(link.clone(), doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(matches!(renew().await, Err(Error::SharedLinkUnavailable)));
    tokens
        .update_one(link.clone(), doc! {"$unset":{"revoked":1}})
        .await
        .unwrap();
    sessions
        .update_one(
            doc! {"_id":&guest.lease},
            doc! {"$set":{"rustShellLeaseExpires":0}},
        )
        .await
        .unwrap();
    assert!(matches!(renew().await, Err(Error::SharedLinkUnavailable)));
    guest_repo
        .discard_shared_session(&guest.lease, &token_hash(&secret))
        .await
        .unwrap();
    let stale_shared = repo
        .issue_shared_session(&secret, &scope, primary_mount, None)
        .await
        .unwrap()
        .unwrap();
    let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 60000);
    tokens
        .update_one(link.clone(), doc! {"$set":{"expiresIfUnused":expires}})
        .await
        .unwrap();
    assert!(repo.inspect_shared_link(&secret).await.unwrap().is_some());
    assert!(tokens
        .find_one(doc! {"_id":token_hash(&secret),"expiresIfUnused":expires})
        .await
        .unwrap()
        .is_some());
    let preview = repo.inspect_shared_link(&secret).await.unwrap().unwrap();
    let parent = doc! {"_id":"preview-parent", "grainId":"owned","accountId":"alice","forSharing":false,
    "owner":{"webkey":null}, "parentToken":"preview-root"};
    let mut root = parent.clone();
    root.insert("_id", "preview-root");
    root.remove("parentToken");
    root.remove("owner");
    root.remove("forSharing");
    tokens.insert_many([parent, root]).await.unwrap();
    tokens
        .update_one(link.clone(), doc! {"$set":{"parentToken":"preview-parent"}})
        .await
        .unwrap();
    assert_eq!(
        repo.inspect_shared_link(&secret).await.unwrap(),
        Some(preview.clone())
    );
    let root = doc! {"_id":"preview-root"};
    for owner in [
        doc! {"grain":{"grainId":"holder"}},
        doc! {"frontend":null},
        doc! {"internet":{}},
        doc! {"clientPowerboxRequest":{"grainId":"holder"}},
        doc! {"clientPowerboxRequest":{"sessionId":"request"}},
        doc! {"clientPowerboxOffer":{"sessionId":"offer"}},
    ] {
        tokens
            .update_one(root.clone(), doc! {"$set":{"owner":owner}})
            .await
            .unwrap();
        assert_eq!(
            repo.inspect_shared_link(&secret).await.unwrap().as_ref(),
            Some(&preview)
        );
    }
    for owner in [
        doc! {"user":{"accountId":"alice"}},
        doc! {"grain":{"grainId":""}},
        doc! {"grain":{"grainId":"holder"},"user":{"accountId":"alice"}},
        doc! {"webkey":null,"user":{"accountId":"alice"}},
    ] {
        tokens
            .update_one(root.clone(), doc! {"$set":{"owner":owner}})
            .await
            .unwrap();
        assert!(repo.inspect_shared_link(&secret).await.unwrap().is_none());
    }
    tokens
        .update_one(root.clone(), doc! {"$unset":{"owner":1}})
        .await
        .unwrap();
    for owner in [
        doc! {"user":{"accountId":"alice"}},
        doc! {"grain":{"grainId":"holder"}},
        doc! {"frontend":null},
        doc! {"internet":{}},
        doc! {"clientPowerboxRequest":{"grainId":"holder"}},
        doc! {"clientPowerboxRequest":{"sessionId":"request"}},
        doc! {"clientPowerboxOffer":{"sessionId":"offer"}},
    ] {
        let previous = tokens
            .find_one_and_update(link.clone(), doc! {"$set":{"owner":owner}})
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            repo.inspect_shared_link(&secret).await,
            Err(Error::SharedLinkUnavailable)
        ));
        assert!(matches!(
            repo.issue_shared_session(&secret, &scope, primary_mount, None)
                .await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens.replace_one(link.clone(), previous).await.unwrap();
    }
    for admin in ["share-admin-a", "share-admin-b"] {
        users
            .insert_one(doc! {"_id":admin,"isAdmin":true})
            .await
            .unwrap();
    }
    tokens
        .update_one(
            root.clone(),
            doc! {"$set":{"requirements":[{"userIsAdmin":"share-admin-a"}]}},
        )
        .await
        .unwrap();
    let requirements = vec![
        doc! {"userIsAdmin":"share-admin-b"},
        doc! {"userIsAdmin":"share-admin-a"},
    ];
    tokens
        .update_one(link.clone(), doc! {"$set":{"requirements":requirements}})
        .await
        .unwrap();
    let gated = guest_repo
        .issue_shared_session(&secret, &scope, primary_mount, None)
        .await
        .unwrap()
        .unwrap();
    let gated_hash = token_hash(&secret);
    for admin in ["share-admin-a", "share-admin-b"] {
        users
            .update_one(doc! {"_id":admin}, doc! {"$set":{"isAdmin":false}})
            .await
            .unwrap();
        assert!(matches!(
            repo.inspect_shared_link(&secret).await,
            Err(Error::SharedLinkUnavailable)
        ));
        assert!(matches!(
            guest_repo
                .issue_shared_session(&secret, &scope, primary_mount, None)
                .await,
            Err(Error::SharedLinkUnavailable)
        ));
        assert!(matches!(
            guest_repo
                .try_renew_shared_session(&gated.lease, &scope, &gated_hash, None)
                .await,
            Err(Error::SharedLinkUnavailable)
        ));
        users
            .update_one(doc! {"_id":admin}, doc! {"$set":{"isAdmin":true}})
            .await
            .unwrap();
    }
    assert_eq!(
        guest_repo
            .try_renew_shared_session(&gated.lease, &scope, &gated_hash, None)
            .await
            .unwrap(),
        SharedRenewal::Renewed
    );
    tokens
        .update_one(
            link.clone(),
            doc! {"$push":{"requirements":{"tokenValid":"another-token"}}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.inspect_shared_link(&secret).await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens.insert_many([
        doc! {"_id":"another-token","parentToken":"dependency-root","requirements":[{"tokenValid":"nested-token"}]},
        doc! {"_id":"nested-token","requirements":[{"tokenValid":"dependency-root"}]},
        doc! {"_id":"dependency-root","requirements":[{"userIsAdmin":"share-admin-a"}]},
    ]).await.unwrap();
    let renew_gated =
        || guest_repo.try_renew_shared_session(&gated.lease, &scope, &gated_hash, None);
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    Box::pin(exercise_permission_requirements(
        &guest_repo,
        &gated.lease,
        &scope,
        &gated_hash,
    ))
    .await;
    assert!(matches!(
        repo.inspect_shared_link(&secret).await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(
            doc! {"_id":"dependency-root"},
            doc! {"$pull":{"requirements":{"permissionsHeld":{"$exists":true}}}},
        )
        .await
        .unwrap();
    for change in [
        doc! {"revoked":true},
        doc! {"suspended":true},
        doc! {"parentToken":"another-token"},
    ] {
        tokens
            .update_one(doc! {"_id":"dependency-root"}, doc! {"$set":&change})
            .await
            .unwrap();
        assert!(matches!(
            renew_gated().await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens
            .update_one(doc! {"_id":"dependency-root"}, doc! {"$unset":change})
            .await
            .unwrap();
    }
    tokens
        .update_one(
            doc! {"_id":"nested-token"},
            doc! {"$set":{"grainId":"owned"}},
        )
        .await
        .unwrap();
    // Validity is independent of the token's capability type and issuer.
    assert!(repo.inspect_shared_link(&secret).await.unwrap().is_some());
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens.update_one(doc! {"_id":"nested-token"}, doc! {"$set":{"accountId":"alice","owner":{"webkey":null},"forSharing":true,"parentToken":"valid-grain-root"}}).await.unwrap();
    tokens.insert_one(doc! {"_id":"valid-grain-root","accountId":"alice","grainId":"owned","owner":{"webkey":null},"forSharing":true}).await.unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    for change in [doc! {"revoked":true}, doc! {"parentToken":"nested-token"}] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"valid-grain-root"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            renew_gated().await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens
            .replace_one(doc! {"_id":"valid-grain-root"}, previous)
            .await
            .unwrap();
    }
    tokens.insert_many([
        doc! {"_id":"object-child","parentToken":"object-root","owner":{"grain":{"grainId":"owned"}}},
        doc! {"_id":"object-root","grainId":"owned","objectId":{"wakeLockNotification":1},"owner":{"grain":{"grainId":"owned"}}},
    ]).await.unwrap();
    tokens
        .update_one(
            doc! {"_id":"valid-grain-root"},
            doc! {"$set":{"requirements":[{"tokenValid":"object-child"}]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    for change in [
        doc! {"revoked":true},
        doc! {"suspended":true},
        doc! {"trashed":now},
        doc! {"expires":now},
        doc! {"requirements":[{"tokenValid":"object-child"}]},
    ] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"object-root"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            renew_gated().await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens
            .replace_one(doc! {"_id":"object-root"}, previous)
            .await
            .unwrap();
    }
    tokens
        .delete_many(doc! {"_id":{"$in":["another-token","nested-token","dependency-root","valid-grain-root","object-root","object-child"]}})
        .await
        .unwrap();
    guest_repo
        .discard_shared_session(&gated.lease, &gated_hash)
        .await
        .unwrap();
    users
        .delete_many(doc! {"_id":{"$in":["share-admin-a","share-admin-b"]}})
        .await
        .unwrap();
    tokens
        .update_one(link.clone(), doc! {"$unset":{"requirements":1}})
        .await
        .unwrap();
    tokens
        .update_one(
            root.clone(),
            doc! {"$set":{"requirements":[{"permissionsHeld":{"accountId":"other","grainId":"owned"}}]}},
        )
        .await
        .unwrap();
    assert!(repo.inspect_shared_link(&secret).await.unwrap().is_none());
    tokens
        .update_one(root.clone(), doc! {"$unset":{"requirements":1}})
        .await
        .unwrap();
    for (field, value) in [
        ("parentToken", Bson::from("preview-parent")),
        ("revoked", Bson::Boolean(true)),
        ("grainId", Bson::from("different-grain")),
    ] {
        tokens
            .update_one(root.clone(), doc! {"$set":{(field):value}})
            .await
            .unwrap();
        assert!(matches!(
            repo.inspect_shared_link(&secret).await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens
            .update_one(root.clone(), doc! {"$unset":{(field):1}})
            .await
            .unwrap();
    }
    tokens
        .delete_many(doc! {"_id":{"$in":["preview-root","preview-parent"]}})
        .await
        .unwrap();
    assert!(matches!(
        repo.inspect_shared_link(&secret).await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(link.clone(), doc! {"$unset":{"parentToken":1}})
        .await
        .unwrap();
    for (field, value) in [
        ("expiresIfUnused", Bson::DateTime(DateTime::from_millis(1))),
        ("revoked", Bson::Boolean(true)),
        ("objectId", Bson::Document(doc! {})),
    ] {
        tokens
            .update_one(link.clone(), doc! {"$set":{(field):value}})
            .await
            .unwrap();
        assert!(matches!(
            repo.inspect_shared_link(&secret).await,
            Err(Error::SharedLinkUnavailable)
        ));
        tokens
            .update_one(link.clone(), doc! {"$unset":{(field):1}})
            .await
            .unwrap();
    }
    tokens
        .delete_one(doc! {"_id":token_hash(&secret)})
        .await
        .unwrap();
    let state = Box::pin(repo.sharing_state(&cookie, &issued))
        .await
        .unwrap();
    assert_eq!(state["defaultRole"], "0");
    assert_eq!(state["roles"][0]["title"], "Writer");
    let grants = state["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 3);
    let root = grants.iter().find(|g| g["id"] == "access-root").unwrap();
    assert_eq!(root["editable"], true);
    assert_eq!(root["role"], "0");
    let person = grants.iter().find(|g| g["id"] == "access-person").unwrap();
    assert_eq!(person["role"], "custom");
    assert_eq!(person["recipient"], "Bob");
    assert_eq!(person["recipientPictureUrl"], "/profile-picture/avatar");
    assert_eq!(person["inherited"], true);
    assert_eq!(person["editable"], false);
    assert!(grants
        .iter()
        .any(|g| g["id"] == "access-app" && g["kind"] == "grain"));
    collection("grains")
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$unset":{"private":1,"cachedViewInfo":1}},
        )
        .await
        .unwrap();
    tokens.insert_many([
        doc! {"_id":"access-child","grainId":"owned","accountId":"alice","parentToken":"access-root","forSharing":true},
        doc! {"_id":"access-suspended","grainId":"owned","accountId":"alice","forSharing":true,"suspended":true},
        doc! {"_id":"access-foreign-grain","grainId":"other","accountId":"alice","forSharing":true},
        doc! {"_id":"access-direct","grainId":"owned","accountId":"alice","owner":{"user":{"accountId":"sharing-recipient"}}},
    ]).await.unwrap();
    for id in [
        "access-person",
        "access-object",
        "access-app",
        "access-other",
        "access-revoked",
        "access-child",
        "access-suspended",
        "access-foreign-grain",
    ] {
        assert!(
            matches!(
                Box::pin(repo.update_share(&cookie, &issued, id, GrantChange::Revoke)).await,
                Err(Error::GrantNotEditable)
            ),
            "{id}"
        );
    }
    Box::pin(repo.update_share(&cookie, &issued, "access-direct", GrantChange::Revoke))
        .await
        .unwrap();
    assert!(tokens
        .find_one(doc! {"_id":"access-direct","revoked":true})
        .await
        .unwrap()
        .is_some());
    // Remove the synthetic child before checking the public-grain projection.
    tokens
        .delete_one(doc! {"_id":"access-child"})
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":"access-root"},
            doc! {"$set":{"roleAssignment":{"addPermissions":[true]}}},
        )
        .await
        .unwrap();
    Box::pin(repo.update_share(
        &cookie,
        &issued,
        "access-root",
        GrantChange::Edit {
            label: Some(("Unlabeled link", "  New label ")),
            role: None,
        },
    ))
    .await
    .unwrap();
    let edited = tokens
        .find_one(doc! {"_id":"access-root"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edited.get_str("petname").unwrap(), "New label");
    assert_eq!(
        edited.get_document("roleAssignment").unwrap(),
        &doc! {"addPermissions":[true]}
    );
    let public = Box::pin(repo.sharing_state(&cookie, &issued))
        .await
        .unwrap();
    assert_eq!(public["grants"].as_array().unwrap().len(), 1);
    assert_eq!(public["grants"][0]["id"], "access-root");
    tokens
        .delete_many(doc! {"_id":{"$regex":"^access-"}})
        .await
        .unwrap();
    collection("users")
        .delete_one(doc! {"_id":"sharing-recipient"})
        .await
        .unwrap();
    // A new Rust process owns neither the previous owner nor shared capabilities.
    sessions
        .insert_one(doc! {"_id":"bridge-session","rustShellSession":true})
        .await
        .unwrap();
    repo.end_previous_native_sessions().await.unwrap();
    for id in [&issued, &stale_shared.lease] {
        assert!(sessions.find_one(doc! {"_id":id}).await.unwrap().is_none());
    }
    assert_eq!(
        sessions
            .delete_one(doc! {"_id":"bridge-session"})
            .await
            .unwrap()
            .deleted_count,
        1
    );
    assert!(matches!(
        Box::pin(repo.create_share(&cookie, &issued, "closed", "all")).await,
        Err(Error::GrainUnavailable)
    ));
    assert!(Box::pin(repo.sharing_state(&cookie, &issued))
        .await
        .is_err());
    tokio::time::timeout(
        Duration::from_secs(2),
        Box::pin(repo.app_revoked(&issued, &owner_launch, owner_proof)),
    )
    .await
    .unwrap();
    collection("plans")
        .delete_one(doc! {"_id":"free"})
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":"share1"},
            doc! {"$set":{"accountId":"bob","owner.user.identityId":"ef".repeat(32)}},
        )
        .await
        .unwrap();
    collection("grains")
        .update_one(doc! {"_id":"shared"}, doc! {"$set":{"private":true}})
        .await
        .unwrap();
    let recipient = repo
        .issue_account_session(&cookie, "shared", &session.origin)
        .await
        .unwrap();
    assert!(!recipient.owned);
    assert!(recipient.lease.starts_with("rr-"));
    assert_eq!(recipient.title, "Personal title");
    assert_eq!(recipient.owner_title, "New owner title");
    let state = Box::pin(repo.sharing_state(&cookie, &recipient.lease))
        .await
        .unwrap();
    assert_eq!(state["owner"], false);
    assert_eq!(state["grants"].as_array().unwrap().len(), 0);
    assert!(matches!(
        Box::pin(repo.update_share(&cookie, &recipient.lease, "share1", GrantChange::Revoke)).await,
        Err(Error::GrantNotEditable)
    ));
    let downstream = Box::pin(repo.create_share(&cookie, &recipient.lease, "Downstream", "all"))
        .await
        .unwrap();
    let downstream_id = token_hash(&downstream);
    let state = Box::pin(repo.sharing_state(&cookie, &recipient.lease))
        .await
        .unwrap();
    assert_eq!(state["grants"][0]["id"], downstream_id);
    assert_eq!(state["grants"][0]["editable"], true);
    repo.keep_recipient_session(&cookie, &recipient.lease, "shared")
        .await
        .unwrap();
    let other_cookie = "93".repeat(32);
    let links = collection("rustShellLinkedSessions");
    let mut other_link = links
        .find_one(doc! {"_id":hash(&cookie)})
        .await
        .unwrap()
        .unwrap();
    other_link.insert("_id", hash(&other_cookie));
    links.insert_one(other_link).await.unwrap();
    assert!(
        Box::pin(repo.sharing_state(&other_cookie, &recipient.lease))
            .await
            .is_err()
    );
    assert!(
        Box::pin(repo.create_share(&other_cookie, &recipient.lease, "Wrong login", "all"))
            .await
            .is_err()
    );
    assert!(repo
        .keep_recipient_session(&other_cookie, &recipient.lease, "shared")
        .await
        .is_err());
    let other_view = repo
        .issue_account_session(&other_cookie, "shared", &session.origin)
        .await
        .unwrap();
    repo.revoke(&other_cookie).await.unwrap();
    assert!(sessions
        .find_one(doc! {"_id":other_view.lease})
        .await
        .unwrap()
        .is_none());
    assert!(sessions
        .find_one(doc! {"_id":&recipient.lease})
        .await
        .unwrap()
        .is_some());
    tokens
        .update_one(doc! {"_id":"share1"}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(repo
        .keep_recipient_session(&cookie, &recipient.lease, "shared")
        .await
        .is_err());
    assert!(Box::pin(repo.sharing_state(&cookie, &recipient.lease))
        .await
        .is_err());
    assert!(Box::pin(repo.update_share(
        &cookie,
        &recipient.lease,
        &downstream_id,
        GrantChange::Revoke
    ))
    .await
    .is_err());
    assert!(repo
        .inspect_shared_link(&downstream)
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .issue_account_session(&cookie, "shared", &session.origin)
        .await
        .is_err());
    tokens
        .update_one(doc! {"_id":"share1"}, doc! {"$unset":{"revoked":1}})
        .await
        .unwrap();
    repo.discard_account_session(&recipient.lease)
        .await
        .unwrap();
    assert!(matches!(
        repo.issue_account_session(&cookie, "trash", &session.origin)
            .await,
        Err(Error::GrainUnavailable)
    ));
    assert!(collection("sessions")
        .find_one(doc! {})
        .await
        .unwrap()
        .is_none());
    assert_eq!(session.info().await.unwrap().account.name, "Alice");
    assert_eq!(
        repo.grain_owner_for_restart(&cookie, "owned")
            .await
            .unwrap(),
        "alice"
    );
    for id in ["shared", "missing-grain"] {
        assert!(matches!(
            repo.grain_owner_for_restart(&cookie, id).await,
            Err(Error::GrainOwnerRequired)
        ));
    }
    assert!(matches!(
        repo.grain_owner_for_restart(&"f".repeat(64), "owned").await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.grain_owner_for_restart(&cookie, "../owned").await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        session.restart_grain("owned").await.unwrap_err().0,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let mut root = repo.root_watch();
    let initial = root.root_snapshot(&repo, &cookie, None).await.unwrap();
    assert_eq!(initial.grains.len(), 2);
    let shared = initial.grains.iter().find(|g| g.key == "shared").unwrap();
    assert_eq!(shared.title, "Personal title");
    assert_eq!(shared.owner_title, "New owner title");
    let (entries, total) = session
        .notification_list_watch()
        .notifications(0, false)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert!(initial.has_unread);
    assert_eq!(entries[0].native_path, "/grain/owned");
    assert_eq!(entries[0].href, "https://example.test/grain/owned");
    assert_eq!(
        initial.profile_version,
        hash(r#"["Alice","alice","female",""]"#)
    );
    let apps = session.apps(0, "").await.unwrap();
    assert_eq!(apps.actions.len(), 1);
    assert_eq!(apps.actions[0].grain_count, 2);
    assert_eq!(apps.actions[0].short_description, "Description");
    let query = GrainQuery {
        search: "[literal]".into(),
        ..Default::default()
    };
    let (searched, _) = session.grain_list_watch().grains(0, &query).await.unwrap();
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].key, "owned");
    let trash = GrainQuery {
        trash: true,
        ..Default::default()
    };
    assert_eq!(
        session
            .grain_list_watch()
            .grains(0, &trash)
            .await
            .unwrap()
            .0[0]
            .key,
        "trash"
    );
    let pending = root.root_snapshot(&repo, &cookie, Some(&initial.version));
    let change = async {
        collection("grains")
            .update_one(
                doc! {"_id":"owned"},
                doc! {"$set":{"title":"Changed externally"}},
            )
            .await
            .unwrap();
    };
    let (changed, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(pending, change)
    })
    .await
    .unwrap();
    let changed = changed.unwrap();
    assert!(changed
        .grains
        .iter()
        .any(|g| g.title == "Changed externally"));
    // Another account's activity must not leak via the app version.
    collection("grains")
        .update_one(
            doc! {"_id":"private"},
            doc! {"$set":{"title":"Private change"}},
        )
        .await
        .unwrap();
    assert_eq!(
        session
            .root_watch()
            .snapshot(None)
            .await
            .unwrap()
            .apps_version,
        changed.apps_version
    );
    collection("grains")
        .update_one(doc! {"_id":"trash"}, doc! {"$unset":{"trashed":""}})
        .await
        .unwrap();
    let updated = root
        .root_snapshot(&repo, &cookie, Some(&changed.version))
        .await
        .unwrap();
    assert_ne!(updated.apps_version, changed.apps_version);
    assert_eq!(session.apps(0, "").await.unwrap().actions[0].grain_count, 3);
    // Pending capabilities are invalidated by upstream token revocation.
    let pending = root.root_snapshot(&repo, &cookie, Some(&updated.version));
    let revoke = async {
        collection("users")
            .update_one(
                doc! {"_id":"alice"},
                doc! {"$set":{"services.resume.loginTokens":[]}},
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(pending, revoke)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap_err(), Error::Unauthorized);
    collection("users").update_one(doc!{"_id":"alice"},doc!{"$set":{"services.resume.loginTokens":[{"hashedToken":"login","when":now}],"suspended":false}}).await.unwrap();
    assert_eq!(
        repo.session(&cookie).await.unwrap_err(),
        Error::Unauthorized
    ); // existence, not truthiness
    collection("users")
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$unset":{"suspended":""},"$set":{"expires":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.session(&cookie).await.unwrap_err(),
        Error::Unauthorized
    );
    collection("users")
        .update_one(doc! {"_id":"alice"}, doc! {"$unset":{"expires":""}})
        .await
        .unwrap();
    collection("rustShellLinkedSessions")
        .update_one(doc! {"_id":hash(&cookie)}, doc! {"$set":{"expires":1}})
        .await
        .unwrap();
    assert_eq!(
        repo.session(&cookie).await.unwrap_err(),
        Error::Unauthorized
    );
    collection("rustShellLinkedSessions")
        .update_one(
            doc! {"_id":hash(&cookie)},
            doc! {"$set":{"expires":now.timestamp_millis()+3_600_000}},
        )
        .await
        .unwrap();
    // Expiry must invalidate an idle watch without another database write.
    collection("rustShellLinkedSessions")
        .update_one(
            doc! {"_id":hash(&cookie)},
            doc! {"$set":{"expires":DateTime::now().timestamp_millis()+1500}},
        )
        .await
        .unwrap();
    let mut expiring = repo.root_watch();
    let snapshot = expiring.root_snapshot(&repo, &cookie, None).await.unwrap();
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            expiring.root_snapshot(&repo, &cookie, Some(&snapshot.version))
        )
        .await
        .unwrap()
        .unwrap_err(),
        Error::Unauthorized
    );
    collection("rustShellLinkedSessions")
        .update_one(
            doc! {"_id":hash(&cookie)},
            doc! {"$set":{"expires":now.timestamp_millis()+3_600_000}},
        )
        .await
        .unwrap();
    // An outage is not a logout. The same durable link works after recovery.
    mongo.process.kill().unwrap();
    mongo.process.wait().unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(20), repo.session(&cookie))
            .await
            .unwrap()
            .unwrap_err(),
        Error::Storage(_)
    ));
    mongo.process = start();
    tokio::time::timeout(Duration::from_secs(30), async {
        while session.root_watch().snapshot(None).await.is_err() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(session.info().await.unwrap().account.name, "Alice");
    exercise_confirmation(&repo).await;
    exercise_upgrades(&repo).await;
    exercise_package_installer(&repo).await;
    exercise_app_maintenance(&repo).await;
    exercise_installations(&repo).await;
    exercise_rename(&repo, &session).await;
    exercise_invalidation(&repo).await;
    exercise_transactions(&repo, &session).await;
    exercise_images(&repo).await;
    exercise_login_options(&repo, &session).await;
    exercise_credential_linking(&repo, &session).await;
    exercise_email_delivery(&repo, &session).await;
    exercise_email_login(&repo).await;
    exercise_dev_login(&repo).await;
    Box::pin(exercise_oauth_login(
        &repo,
        &session,
        crate::oauth::Provider::Github,
    ))
    .await;
    Box::pin(exercise_oauth_login(
        &repo,
        &session,
        crate::oauth::Provider::Google,
    ))
    .await;
    Box::pin(super::oidc_tests::exercise(&repo, &session)).await;
    exercise_email_credentials(&repo, &session).await;
    Box::pin(exercise_invitations(&repo)).await;
    exercise_account_settings(&repo, &session).await;
    exercise_profiles(&repo, &session).await;
    exercise_notifications(&repo, &session).await;
    exercise_background_activity(&repo).await;
    exercise_notification_details(&repo, &session).await;
    exercise_grain_management(&repo, &session).await;
    exercise_trash(&repo, &session).await;
    exercise_deletion(&repo, &session).await;
    exercise_backups(&repo, &session).await;
    exercise_restore_policy(&repo).await;
    assert!(session.logout().await.is_ok());
    assert_eq!(
        repo.session(&cookie).await.unwrap_err(),
        Error::Unauthorized
    );
}

#[test]
fn dates_match_javascript_and_hashes_match_existing_tokens() {
    use super::presentation::date;
    assert_eq!(
        date(Some(&DateTime::from_millis(0).into())),
        "1970-01-01T00:00:00.000Z"
    );
    assert_eq!(
        date(Some(&DateTime::from_millis(120).into())),
        "1970-01-01T00:00:00.120Z"
    );
    assert_eq!(
        date(Some(&DateTime::from_millis(-1).into())),
        "1969-12-31T23:59:59.999Z"
    );
    assert_eq!(date(Some(&0.into())), "");
    assert_eq!(
        hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

async fn exercise_permission_requirements(repo: &Repository, lease: &str, scope: &str, hash: &str) {
    let renew_gated = || Box::pin(repo.try_renew_shared_session(lease, scope, hash, None));
    let required_grain = doc! {"_id":"permission-source"};
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let now = DateTime::now();
    grains
        .insert_one(
            doc! {"_id":"permission-source","userId":"bob","private":true,
            "cachedViewInfo":{"permissions":[{"name":"read"},{"name":"write"}]}},
        )
        .await
        .unwrap();
    tokens.update_one(doc! {"_id":"dependency-root"}, doc! {"$push":{"requirements":{
        "permissionsHeld":{"grainId":"permission-source","accountId":"bob","permissions":[false,true,false]}
    }}}).await.unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    grains
        .update_one(required_grain.clone(), doc! {"$set":{"userId":"carol"}})
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
    for visibility in [
        doc! {"$set":{"private":false}},
        doc! {"$unset":{"private":1}},
    ] {
        grains
            .update_one(required_grain.clone(), visibility)
            .await
            .unwrap();
        for (write, expected) in [
            (true, SharedRenewal::Renewed),
            (false, SharedRenewal::Denied),
        ] {
            grains
                .update_one(
                    required_grain.clone(),
                    doc! {"$set":{"cachedViewInfo.roles":[
                        {"permissions":[true,true]}, {"default":true,"permissions":[false,write]}
                    ]}},
                )
                .await
                .unwrap();
            assert_eq!(renew_gated().await.unwrap(), expected);
        }
    }
    grains
        .update_one(
            required_grain.clone(),
            doc! {"$set":{"private":true},"$unset":{"cachedViewInfo.roles":1}},
        )
        .await
        .unwrap();
    let account_rights =
        doc! {"grainId":"permission-source","accountId":"bob","permissions":[true,true]};
    tokens
        .update_one(
            doc! {"_id":"dependency-root"},
            doc! {"$push":{"requirements":{"permissionsHeld":account_rights}}},
        )
        .await
        .unwrap();
    let future = DateTime::from_millis(now.timestamp_millis() + 60_000);
    let direct = doc! {"grainId":"permission-source","accountId":"carol","owner":{"user":{"accountId":"bob"}}};
    let mut read = direct.clone();
    read.extend(doc! {
        "_id":"direct-read","requirements":[{"userIsAdmin":"share-admin-b"}],
        "roleAssignment":{"allAccess":null,"removePermissions":[false,true]}
    });
    let mut write = direct;
    write.extend(doc! {
        "_id":"direct-write","expires":future,"expiresIfUnused":future,"requirements":[{"tokenValid":"grant-dependency"}],
        "roleAssignment":{"none":null,"addPermissions":[false,true]}
    });
    tokens.insert_many([read, write,
        doc! {"_id":"grant-dependency","parentToken":"grant-parent","requirements":[{"tokenValid":"grant-parent"}]},
        doc! {"_id":"grant-parent","expires":future,"requirements":[{"userIsAdmin":"share-admin-a"}]},
    ]).await.unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    let mask_for = |principal| async move {
        let mut snapshot = repo
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .unwrap();
        let mut until = i64::MAX;
        let mask = Box::pin(repo.effective_permissions(
            &mut snapshot,
            "permission-source",
            principal,
            2,
            &mut until,
        ))
        .await
        .unwrap();
        (mask, until)
    };
    assert_eq!(
        mask_for(shared_links::Principal::Account("bob".into())).await,
        (vec![true, true], future.timestamp_millis())
    );
    tokens.insert_one(doc! {"_id":"partial-webkey","grainId":"permission-source","accountId":"bob","roleAssignment":{"none":null,"addPermissions":[false,true]}}).await.unwrap();
    let webkey = || shared_links::Principal::Token("partial-webkey".into());
    assert_eq!(mask_for(webkey()).await.0, [false, true]);
    for change in [
        doc! {"expires":now},
        doc! {"expiresIfUnused":now},
        doc! {"expires":"invalid"},
        doc! {"revoked":true},
        doc! {"trashed":now},
        doc! {"suspended":true},
        doc! {"parentToken":"other"},
        doc! {"requirements":[{"userIsAdmin":"nobody"}]},
        doc! {"owner.user.accountId":"charlie"},
        doc! {"accountId":"other-sharer"},
    ] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"direct-write"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
        assert_eq!(
            mask_for(shared_links::Principal::Account("bob".into()))
                .await
                .0,
            [true, false]
        );
        assert_eq!(mask_for(webkey()).await.0, [false, false]);
        tokens
            .replace_one(doc! {"_id":"direct-write"}, previous)
            .await
            .unwrap();
    }
    for change in [
        doc! {"expires":now},
        doc! {"revoked":true},
        doc! {"suspended":true},
        doc! {"parentToken":"grant-dependency"},
        doc! {"requirements":[{"userIsAdmin":"nobody"}]},
        doc! {"parentToken":"missing"},
        doc! {"requirements":[{"permissionsHeld":{"grainId":"permission-source","accountId":"bob","permissions":[false,true]}}]},
    ] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"grant-parent"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
        tokens
            .replace_one(doc! {"_id":"grant-parent"}, previous)
            .await
            .unwrap();
    }
    // The write grant depends on a token in another grain. That token asks for
    // Bob's read permission, which his independent read grant can establish.
    grains
        .insert_one(
            doc! {"_id":"nested-source","private":true,"userId":"nested-owner",
            "cachedViewInfo":{"permissions":[{"name":"use"}]}},
        )
        .await
        .unwrap();
    tokens.insert_one(doc! {"_id":"nested-webkey","grainId":"nested-source","accountId":"nested-owner",
        "forSharing":true,"owner":{"webkey":null},"roleAssignment":{"allAccess":null},
        "requirements":[{"permissionsHeld":{"grainId":"permission-source","accountId":"bob","permissions":[true]}}]}).await.unwrap();
    let previous = tokens.find_one_and_update(doc! {"_id":"grant-parent"}, doc! {"$push":{"requirements":{
        "permissionsHeld":{"grainId":"nested-source","tokenId":"nested-webkey","permissions":[true]}
    }}}).await.unwrap().unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            doc! {"_id":"nested-webkey"},
            doc! {"$set":{"requirements.0.permissionsHeld.permissions":[false,true]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
    tokens
        .update_one(
            doc! {"_id":"direct-read"},
            doc! {"$unset":{"roleAssignment.removePermissions":1}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            doc! {"_id":"direct-read"},
            doc! {"$set":{"roleAssignment.removePermissions":[false,true]}},
        )
        .await
        .unwrap();
    tokens
        .replace_one(doc! {"_id":"grant-parent"}, previous)
        .await
        .unwrap();
    tokens
        .delete_one(doc! {"_id":"nested-webkey"})
        .await
        .unwrap();
    grains
        .delete_one(doc! {"_id":"nested-source"})
        .await
        .unwrap();
    // Bob's read and write grants converge at the same intermediary. Each
    // permission needs an owner-rooted path even when there is a cycle.
    tokens
        .update_many(
            doc! {"_id":{"$in":["direct-read","direct-write"]}},
            doc! {"$set":{"accountId":"intermediary"}},
        )
        .await
        .unwrap();
    tokens.insert_many([
        doc! {"_id":"upstream","grainId":"permission-source","accountId":"carol","owner":{"user":{"accountId":"intermediary"}},"roleAssignment":{"allAccess":null}},
        doc! {"_id":"back-edge","grainId":"permission-source","accountId":"bob","owner":{"user":{"accountId":"intermediary"}},"roleAssignment":{"allAccess":null}},
    ]).await.unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    for change in [
        doc! {"roleAssignment.removePermissions":[false,true]},
        doc! {"expiresIfUnused":now},
        doc! {"revoked":true},
    ] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"upstream"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
        tokens
            .replace_one(doc! {"_id":"upstream"}, previous)
            .await
            .unwrap();
    }
    tokens
        .update_many(
            doc! {"_id":{"$in":["direct-read","direct-write"]}},
            doc! {"$set":{"accountId":"carol"}},
        )
        .await
        .unwrap();
    tokens
        .delete_many(doc! {"_id":{"$in":["upstream","back-edge"]}})
        .await
        .unwrap();
    let ancestor = doc! {"grainId":"permission-source","accountId":"carol","owner":{"webkey":null},
    "forSharing":true,"roleAssignment":{"allAccess":null}};
    let mut saved_root = ancestor.clone();
    saved_root.extend(doc! {"_id":"saved-root","expiresIfUnused":future,"requirements":[{"tokenValid":"grant-parent"}]});
    let mut saved_parent = ancestor;
    saved_parent.extend(doc! {"_id":"saved-parent","parentToken":"saved-root","owner":{"grain":{"grainId":"holder"}}});
    tokens
        .insert_many([saved_parent, saved_root])
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":"direct-write"},
            doc! {"$set":{"parentToken":"saved-parent"},"$unset":{"accountId":1}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    for change in [
        doc! {"roleAssignment.removePermissions":[false,true]},
        doc! {"expiresIfUnused":now},
        doc! {"revoked":true},
        doc! {"grainId":"other-grain"},
        doc! {"accountId":"other-owner"},
        doc! {"parentToken":"saved-parent"},
        doc! {"requirements":[{"userIsAdmin":"nobody"}]},
    ] {
        let previous = tokens
            .find_one_and_update(doc! {"_id":"saved-root"}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
        tokens
            .replace_one(doc! {"_id":"saved-root"}, previous)
            .await
            .unwrap();
    }
    tokens
        .delete_many(doc! {"_id":{"$in":["saved-root","saved-parent"]}})
        .await
        .unwrap();
    // The dead path must not prevent another grant from proving the same rights.
    tokens
        .update_one(
            doc! {"_id":"direct-read"},
            doc! {"$unset":{"roleAssignment.removePermissions":1}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .delete_many(doc! {"_id":{"$in":["direct-read","direct-write"]}})
        .await
        .unwrap();
    grains
        .update_one(required_grain.clone(), doc! {"$set":{"userId":"bob"}})
        .await
        .unwrap();
    tokens.insert_many([
        doc! {"_id":"rights-issuer-grant","grainId":"permission-source","accountId":"bob","owner":{"user":{"accountId":"rights-issuer"}},"roleAssignment":{"allAccess":null}},
        doc! {"_id":"rights-root","grainId":"permission-source","accountId":"rights-issuer","owner":{"webkey":null},"forSharing":true,"requirements":[{"tokenValid":"grant-dependency"}],
              "roleAssignment":{"roleId":0}},
        doc! {"_id":"rights-child","parentToken":"rights-root","grainId":"permission-source","accountId":"rights-issuer","owner":{"webkey":null},"forSharing":true,
              "roleAssignment":{"allAccess":null}},
    ]).await.unwrap();
    grains
        .update_one(
            required_grain.clone(),
            doc! {"$set":{"cachedViewInfo.roles":[{"default":true,"permissions":[true,false]}]}},
        )
        .await
        .unwrap();
    let held =
        doc! {"grainId":"permission-source","tokenId":"rights-child","permissions":[false,true]};
    tokens
        .update_one(
            doc! {"_id":"nested-token"},
            doc! {"$push":{"requirements":{"permissionsHeld":held}}},
        )
        .await
        .unwrap();
    let rights_root = doc! {"_id":"rights-root"};
    assert!(matches!(
        renew_gated().await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(
            rights_root.clone(),
            doc! {"$set":{"roleAssignment.addPermissions":[false,true]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            doc! {"_id":"rights-issuer-grant"},
            doc! {"$set":{"roleAssignment.removePermissions":[false,true]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Denied);
    tokens
        .update_one(
            doc! {"_id":"rights-issuer-grant"},
            doc! {"$unset":{"roleAssignment.removePermissions":1}},
        )
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":"rights-child"},
            doc! {"$set":{"roleAssignment.removePermissions":[false,true]}},
        )
        .await
        .unwrap();
    assert!(matches!(
        renew_gated().await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(
            doc! {"_id":"nested-token"},
            doc! {"$set":{"requirements.1.permissionsHeld.permissions":[]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            rights_root.clone(),
            doc! {"$set":{"requirements":[{"userIsAdmin":"share-admin-a"}]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            rights_root.clone(),
            doc! {"$push":{"requirements":{"userIsAdmin":"not-an-admin"}}},
        )
        .await
        .unwrap();
    assert!(matches!(
        renew_gated().await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(
            rights_root.clone(),
            doc! {"$set":{"requirements":[{"tokenValid":"dependency-root"}]}},
        )
        .await
        .unwrap();
    assert_eq!(renew_gated().await.unwrap(), SharedRenewal::Renewed);
    tokens
        .update_one(
            rights_root,
            doc! {"$unset":{"requirements":1},"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        renew_gated().await,
        Err(Error::SharedLinkUnavailable)
    ));
    tokens
        .update_one(
            doc! {"_id":"nested-token"},
            doc! {"$pull":{"requirements":{"permissionsHeld":{"$exists":true}}}},
        )
        .await
        .unwrap();
    tokens
        .delete_many(
            doc! {"_id":{"$in":["rights-child","rights-root","rights-issuer-grant","grant-dependency","grant-parent"]}},
        )
        .await
        .unwrap();
    for change in [
        doc! {"suspended":true},
        doc! {"trashed":now},
        doc! {"cachedViewInfo.permissions":[{"name":"read"}]},
    ] {
        grains
            .update_one(required_grain.clone(), doc! {"$set":&change})
            .await
            .unwrap();
        assert!(matches!(
            renew_gated().await,
            Err(Error::SharedLinkUnavailable)
        ));
        grains
            .update_one(required_grain.clone(), doc! {"$unset":change})
            .await
            .unwrap();
    }
    grains.delete_one(required_grain).await.unwrap();
}

async fn exercise_standalone_login(repo: &Repository, webkey: &str, login: &str) {
    let browser = hash("visitor-browser");
    let domain = "viewer.test";
    let origin = "https://viewer.test";
    repo.db
        .collection::<Document>("standaloneDomains")
        .insert_one(doc! {"_id":domain, "token":webkey})
        .await
        .unwrap();
    let nonce = repo
        .start_standalone_login(domain, origin, "/folder", &browser)
        .await
        .unwrap();
    let id = hash(&nonce);
    let (approved_origin, code) = repo.approve_standalone(&id, login).await.unwrap();
    assert_eq!(approved_origin, origin);
    assert!(repo.approve_standalone(&id, login).await.is_err());
    assert!(repo
        .complete_standalone("https://other.test", &nonce, &code, &browser, &[])
        .await
        .is_err());
    assert!(repo
        .complete_standalone(origin, "different-browser", &code, &browser, &[])
        .await
        .is_err());
    let (cookie, path) = repo
        .complete_standalone(origin, &nonce, &code, &browser, &[])
        .await
        .unwrap();
    assert_eq!(path, "/folder");
    assert!(repo
        .complete_standalone(origin, &nonce, &code, &browser, &[])
        .await
        .is_err());
    assert!(repo.session_by_key(&hash(&cookie)).await.is_err());
    assert_eq!(
        repo.standalone_login_key(origin, &cookie, webkey)
            .await
            .unwrap(),
        Some(hash(login))
    );
    assert_eq!(
        repo.standalone_login_key(origin, &cookie, "different-link")
            .await
            .unwrap(),
        None
    );
    let views = repo.db.collection::<Document>("sessions");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let pending = token_hash("standalone-pending-result");
    views
        .insert_one(
            doc! {"_id":"standalone-provider", "rustStandaloneLogin":hash(&cookie),
            "parentOrigin":origin, "powerboxRequest":{"requestingSession":"standalone-requester"},
            "powerboxView":{"fulfill":{"token":"standalone-pending-result"}}},
        )
        .await
        .unwrap();
    tokens.insert_one(doc! {"_id":&pending,"owner":{"clientPowerboxRequest":{"sessionId":"standalone-requester"}}})
        .await.unwrap();
    repo.end_standalone_login("https://other.test", &browser, &[])
        .await
        .unwrap();
    assert!(tokens
        .find_one(doc! {"_id":&pending})
        .await
        .unwrap()
        .is_some());
    repo.end_standalone_login(origin, &browser, &[])
        .await
        .unwrap();
    assert!(views
        .find_one(doc! {"_id":"standalone-provider"})
        .await
        .unwrap()
        .is_none());
    assert!(tokens
        .find_one(doc! {"_id":pending})
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .issue_shared_session(
            webkey,
            "expired-grant",
            SharedMount {
                origin,
                domain: Some(domain),
                cookie: Some(&cookie)
            },
            Some(&hash(login))
        )
        .await
        .is_err());
}

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn direct_link_previews_are_recipient_only() {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    let bob = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap();
    let carol = repo
        .login_with_dev_account("Carol", true, None)
        .await
        .unwrap();
    let recipient = repo.authorize(&bob.token).await.unwrap().account_id;
    let key = "direct-share";
    let tokens = repo.db.collection::<Document>("apiTokens");
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":"direct","userId":"owner","private":true,"title":"Owner title"})
        .await
        .unwrap();
    tokens.insert_one(doc! {
        "_id":token_hash(key),"grainId":"direct","accountId":"owner","roleAssignment":{"allAccess":null},
        "owner":{"user":{"accountId":recipient,"title":"Recipient title"}}
    }).await.unwrap();
    let bob_login = hash(&bob.token);
    let carol_login = hash(&carol.token);
    for (login, expected) in [
        (None, None),
        (Some(carol_login.as_str()), None),
        (Some(bob_login.as_str()), Some("direct")),
    ] {
        let preview = repo
            .preview_shared_link(key, login, LinkScope::MainShell)
            .await
            .unwrap()
            .unwrap();
        assert!(preview.recipient_only && !preview.can_save && !preview.guests_allowed);
        assert_eq!(preview.title, "Shared grain");
        assert_eq!(preview.visitor.is_some(), login.is_some());
        assert_eq!(
            preview.visitor.and_then(|v| v.existing_grain_id).as_deref(),
            expected
        );
    }
    assert!(matches!(
        repo.preview_shared_link(key, Some(&bob_login), LinkScope::BearerOnly)
            .await,
        Err(Error::SharedLinkUnavailable)
    ));
    for change in [
        doc! {"revoked":true},
        doc! {"trashed":DateTime::now()},
        doc! {"suspended":true},
        doc! {"expires":DateTime::from_millis(0)},
        doc! {"owner.webkey":null},
        doc! {"grainId":"deleted"},
        doc! {"owner.user.accountId":"deleted"},
        doc! {"objectId":"not a grain link"},
        doc! {"frontendRef":{"identity":"other"}},
    ] {
        let original = tokens
            .find_one_and_update(doc! {"_id":token_hash(key)}, doc! {"$set":change})
            .await
            .unwrap()
            .unwrap();
        for login in [None, Some(carol_login.as_str()), Some(bob_login.as_str())] {
            assert!(matches!(
                repo.preview_shared_link(key, login, LinkScope::MainShell)
                    .await,
                Err(Error::SharedLinkUnavailable)
            ));
        }
        tokens
            .replace_one(doc! {"_id":token_hash(key)}, original)
            .await
            .unwrap();
    }
}

async fn exercise_recipient_link(repo: &Repository, origin: &str) {
    let primary_mount = SharedMount {
        origin,
        domain: None,
        cookie: None,
    };
    let users = repo.db.collection::<Document>("users");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let key = "recipient-issued-webkey";
    let hash = token_hash(key);
    users
        .insert_one(doc! {"_id":"resharer","referredBy":"resharer-referrer"})
        .await
        .unwrap();
    users
        .insert_one(doc! {"_id":"resharer-referrer"})
        .await
        .unwrap();
    tokens.insert_many([
        doc! {"_id":&hash,"grainId":"owned","accountId":"resharer","forSharing":true,"owner":{"webkey":null},"roleAssignment":{"none":null}},
        doc! {"_id":"intermediate-grant","grainId":"owned","accountId":"alice","owner":{"user":{"accountId":"intermediate"}},"roleAssignment":{"none":null}},
        doc! {"_id":"circular-grant","grainId":"owned","accountId":"resharer","owner":{"user":{"accountId":"intermediate"}},"roleAssignment":{"allAccess":null}},
        doc! {"_id":"resharer-grant","grainId":"owned","accountId":"intermediate","owner":{"user":{"accountId":"resharer","title":"Personal alias"}},"roleAssignment":{"none":null}},
    ]).await.unwrap();
    assert_eq!(
        repo.inspect_shared_link(key).await.unwrap(),
        Some(shared_links::LinkPreview {
            title: "Personal alias".into(),
            recipient_only: false,
            guests_allowed: true,
            can_save: true,
            visitor: None
        })
    );
    assert!(users
        .find_one(doc! {"_id":"resharer","referredBy":"resharer-referrer"})
        .await
        .unwrap()
        .is_some());
    let view = repo
        .issue_shared_session(key, "reshare", primary_mount, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.title, "Personal alias");
    assert!(users
        .find_one(doc! {"_id":"resharer-referrer","referredAccountIds":["resharer"]})
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        repo.try_renew_shared_session(&view.lease, "reshare", &hash, None)
            .await
            .unwrap(),
        SharedRenewal::RefreshStorage("alice".into())
    );
    tokens
        .update_one(
            doc! {"_id":"intermediate-grant"},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(repo.inspect_shared_link(key).await.unwrap().is_none());
    assert!(repo
        .issue_shared_session(key, "reshare-denied", primary_mount, None)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        repo.try_renew_shared_session(&view.lease, "reshare", &hash, None)
            .await
            .unwrap(),
        SharedRenewal::Denied
    );
    repo.discard_shared_session(&view.lease, &hash)
        .await
        .unwrap();
    tokens
        .delete_many(
            doc! {"_id":{"$in":[hash,"resharer-grant","intermediate-grant","circular-grant"]}},
        )
        .await
        .unwrap();
    users
        .delete_many(doc! {"_id":{"$in":["resharer","resharer-referrer"]}})
        .await
        .unwrap();
}

async fn exercise_profiles(repo: &Repository, session: &crate::session::Session) {
    use crate::read_model::ProfileEdit;
    use base64::{engine::general_purpose::STANDARD, Engine};
    let before = session.profile().await.unwrap();
    let edit = || ProfileEdit {
        expected_version: before.version.clone(),
        name: "Native Alice".into(),
        handle: "native_alice".into(),
        pronoun: "robot".into(),
    };
    for invalid in [
        ProfileEdit {
            name: " ".into(),
            ..edit()
        },
        ProfileEdit {
            handle: "Upper Case".into(),
            ..edit()
        },
        ProfileEdit {
            pronoun: "invalid".into(),
            ..edit()
        },
    ] {
        assert!(matches!(
            repo.update_profile(&session.token, invalid).await,
            Err(Error::Invalid(_))
        ));
    }
    let users = repo.db.collection::<Document>("users");
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"profile.extra":"keep","unverifiedEmail":"keep@example.test"}},
        )
        .await
        .unwrap();
    let updated = session.update_profile(edit()).await.unwrap();
    assert_eq!(updated.name, "Native Alice");
    assert!(matches!(
        repo.update_profile(&session.token, edit()).await,
        Err(Error::Invalid(_))
    ));
    assert_ne!(updated.version, before.version);
    assert_eq!(
        session
            .root_watch()
            .snapshot(None)
            .await
            .unwrap()
            .profile_version,
        updated.version
    );
    let alice = users.find_one(doc! {"_id":"alice"}).await.unwrap().unwrap();
    assert!(alice.get_bool("hasCompletedSignup").unwrap());
    assert_eq!(super::presentation::string(&alice, "profile.extra"), "keep");
    assert_eq!(
        super::presentation::string(&alice, "unverifiedEmail"),
        "keep@example.test"
    );
    let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=").unwrap();
    assert!(matches!(
        repo.update_picture(&session.token, vec![0; 65537]).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        repo.update_picture(&session.token, b"<svg/>".to_vec())
            .await,
        Err(Error::Invalid(_))
    ));
    repo.update_picture(&session.token, png.clone())
        .await
        .unwrap();
    let profile = session.profile().await.unwrap();
    let id = profile
        .picture_url
        .strip_prefix("/profile-picture/")
        .unwrap();
    let assets = repo.db.collection::<Document>("staticAssets");
    let picture = repo
        .image_asset(id, ImageKind::Avatar)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(picture.content, png);
    assert_eq!(picture.mime_type, "image/png");
    assert!(!picture.gzip);
    repo.update_picture(&session.token, png.clone())
        .await
        .unwrap();
    assert_eq!(
        assets
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
            .get_i32("refcount")
            .unwrap(),
        1
    );
    assert_eq!(session.profile().await.unwrap().version, profile.version);
    // The legacy shell hashes the static-host URL, even though native display
    // uses our same-origin endpoint. Both shells must agree on profile versions.
    assert_eq!(
        profile.version,
        hash(&format!(
            r#"["Native Alice","native_alice","robot","https://static.example.test/{id}"]"#
        ))
    );
    let bob_token = "b".repeat(64);
    users.insert_one(doc!{"_id":"profile-bob","profile":{"name":"Bob"},"loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"bob-login","when":DateTime::now()}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&bob_token),"accountId":"profile-bob","loginHash":"bob-login","expires":DateTime::now().timestamp_millis()+3600000}).await.unwrap();
    repo.update_picture(&bob_token, png).await.unwrap();
    assert_eq!(
        assets
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
            .get_i32("refcount")
            .unwrap(),
        2
    );
    assert_eq!(repo.profile(&bob_token).await.unwrap().name, "Bob");
    let jpeg = b"\xff\xd8\xfftest".to_vec();
    repo.update_picture(&session.token, jpeg.clone())
        .await
        .unwrap();
    assert_eq!(
        assets
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
            .get_i32("refcount")
            .unwrap(),
        1
    );
    repo.update_picture(&bob_token, jpeg).await.unwrap();
    assert!(assets.find_one(doc! {"_id":id}).await.unwrap().is_none());
    assets.insert_one(doc!{"_id":"script","mimeType":"text/html","refcount":1,"content":mongodb::bson::Binary{subtype:mongodb::bson::spec::BinarySubtype::Generic,bytes:b"<script/>".to_vec()}}).await.unwrap();
    assert!(repo
        .image_asset("script", ImageKind::Avatar)
        .await
        .unwrap()
        .is_none());
    // A revoke after the transaction's authorization read must conflict with its
    // user write. It cannot commit a stale-authority profile mutation.
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (transaction, _) = write.parts();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"profile.name":"Unauthorized"}}
        )
        .session(&mut *transaction)
        .await
        .is_err());
    write.abort(Ok(())).await.unwrap();
    assert_eq!(
        super::presentation::string(
            &users.find_one(doc! {"_id":"alice"}).await.unwrap().unwrap(),
            "profile.name"
        ),
        "Native Alice"
    );
    assert!(matches!(
        repo.update_profile(&session.token, edit()).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.update_picture(&session.token, b"\xff\xd8\xff".to_vec())
            .await,
        Err(Error::Unauthorized)
    ));
    // Restore the fixture for the caller's durable logout check.
    users.update_one(doc!{"_id":"alice"},doc!{"$set":{"services.resume.loginTokens":[{"hashedToken":"login","when":DateTime::now()}]}}).await.unwrap();
    repo.revoke(&bob_token).await.unwrap();
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn native_scheduled_runs() {
    let (_dir, _mongo, repo) = super::test_replica::fixture().await;
    let jobs = repo.db.collection::<Document>("scheduledJobs");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let token = "scheduled-lease-test";
    let hash = token_hash(token);
    let id = "native-lease-test";
    let past = DateTime::from_millis(0);
    let grain = "lease-scheduler";
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":grain})
        .await
        .unwrap();
    // Adopt an unmarked Meteor job. A newer in-flight job must retain its lease deadline.
    jobs.insert_one(
        doc! {"_id":id,"grainId":grain,"callback":token,"nextPeriodStart":past,
        "period":"daily"},
    )
    .await
    .unwrap();
    let future = DateTime::from_millis(DateTime::now().timestamp_millis() + 600_000);
    jobs.insert_many((0..200).map(|i| {
        doc! {"_id":format!("lease-backlog-{i}"),"grainId":grain,
        "callback":"other","nextPeriodStart":past,"lastKeepAlive":future}
    }))
    .await
    .unwrap();
    repo.prepare_job_queue().await.unwrap();
    let plan = repo.db.run_command(doc! {"explain":{"find":"scheduledJobs",
        "filter":{"rustClaimableAt":{"$lte":DateTime::now()}},"sort":{"rustClaimableAt":1},"limit":1},
        "verbosity":"executionStats"}).await.unwrap();
    let stats = plan.get_document("executionStats").unwrap();
    assert_eq!(stats.get_i32("nReturned").unwrap(), 1);
    assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 1);
    assert_eq!(stats.get_i32("totalKeysExamined").unwrap(), 1);
    tokens
        .insert_one(doc! {"_id":&hash,"owner":{"frontend":Bson::Null}})
        .await
        .unwrap();
    let (a, b) = tokio::join!(repo.claim_due_job(&[]), repo.claim_due_job(&[]));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.is_some(), b.is_some());
    let first = a.or(b).unwrap();
    repo.finish_job(&first, JobOutcome::Disconnected)
        .await
        .unwrap();
    assert!(repo.claim_due_job(&[]).await.unwrap().is_none());
    jobs.update_one(doc! {"_id":id}, doc! {"$set":{"rustClaimableAt":past}})
        .await
        .unwrap();
    let second = repo.claim_due_job(&[]).await.unwrap().unwrap();
    assert!(!repo.renew_job(&first).await.unwrap());
    assert!(repo.renew_job(&second).await.unwrap());
    repo.finish_job(&first, JobOutcome::Ran { cancel: true })
        .await
        .unwrap();
    assert!(tokens.find_one(doc! {"_id":&hash}).await.unwrap().is_some());
    repo.finish_job(&second, JobOutcome::Ran { cancel: false })
        .await
        .unwrap();
    let resumed = jobs.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let next = resumed
        .get_datetime("nextPeriodStart")
        .unwrap()
        .timestamp_millis();
    assert_eq!(next % 86_400_000, 0);
    assert!(next > DateTime::now().timestamp_millis());
    assert!(!resumed.contains_key("rustJobLease"));
    // Exhaust the retry budget on a one-shot and retain its terminal status.
    jobs.update_one(
        doc! {"_id":id},
        doc! {"$unset":{"period":1},"$set":{"nextPeriodStart":past,"rustClaimableAt":past,"rustJobAttempts":6}},
    )
    .await
    .unwrap();
    let exhausted = repo.claim_due_job(&[]).await.unwrap().unwrap();
    assert!(exhausted.exhausted());
    repo.finish_job(&exhausted, JobOutcome::Disconnected)
        .await
        .unwrap();
    assert!(repo.claim_due_job(&[]).await.unwrap().is_none());
    assert!(jobs
        .find_one(doc! {"_id":id,"rustJobStopped":true,"previousError.type":"disconnected"})
        .await
        .unwrap()
        .is_some());
    assert!(tokens.find_one(doc! {"_id":&hash}).await.unwrap().is_none());
    assert!(jobs
        .find_one(doc! {"_id":id,"callback":{"$exists":false},"rustClaimableAt":{"$exists":false}})
        .await
        .unwrap()
        .is_some());
    jobs.delete_many(doc! {"callback":"other","grainId":grain})
        .await
        .unwrap();
    jobs.insert_many((0..50).map(|i| doc! {"_id":format!("lease-active-{i}"),"grainId":grain}))
        .await
        .unwrap();
    repo.check_job_admission(grain).await.unwrap();

    use crate::sandstorm_capnp::grain_capnp::{scheduled_job, SchedulingPeriod};
    let mut message = capnp::message::Builder::new_default();
    let mut job = message.init_root::<scheduled_job::Builder>();
    job.reborrow()
        .init_schedule()
        .set_periodic(SchedulingPeriod::Daily);
    let replacement = "replacement-lease-test";
    tokens.insert_one(doc! {"_id":token_hash(replacement),"owner":{"clientPowerboxOffer":{"sessionId":grain}}}).await.unwrap();
    repo.register_job(
        grain,
        JobRegistration::read(job.into_reader()).unwrap(),
        grain,
        replacement,
    )
    .await
    .unwrap();
    assert!(jobs
        .find_one(doc! {"grainId":grain,"callback":replacement})
        .await
        .unwrap()
        .is_some());

    // The provider stays active while the scheduling grain loses eligibility.
    let provider = "lease-provider";
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":provider})
        .await
        .unwrap();
    let conditions = doc! {"requirements":[]};
    let parent = "lease-object-parent";
    tokens.insert_one(doc! {"_id":parent}).await.unwrap();
    let inherited = doc! {"parentToken":parent, "requirements":[]};
    let parent_watch = repo
        .prepare_object_watch(&inherited, provider, None)
        .await
        .unwrap();
    let mut watch = Box::pin(
        repo.prepare_object_watch(&conditions, provider, Some(grain))
            .await
            .unwrap(),
    );
    tokens.delete_one(doc! {"_id":parent}).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), parent_watch)
        .await
        .unwrap();
    assert!(repo
        .prepare_object_watch(&inherited, provider, None)
        .await
        .is_err());
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut watch)
        .await
        .is_err());
    repo.db
        .collection::<Document>("grains")
        .update_one(doc! {"_id":grain}, doc! {"$set":{"suspended":true}})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), watch)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn native_job_registration() {
    let (_dir, _mongo, repo) = super::test_replica::fixture().await;
    use crate::sandstorm_capnp::grain_capnp::{scheduled_job, SchedulingPeriod};
    let grain = "schedule-quota";
    let jobs = repo.db.collection::<Document>("scheduledJobs");
    let tokens = repo.db.collection::<Document>("apiTokens");
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":grain})
        .await
        .unwrap();
    let mut message = capnp::message::Builder::new_default();
    let mut job = message.init_root::<scheduled_job::Builder>();
    assert!(JobRegistration::read(job.reborrow_as_reader()).is_err()); // Default one-shot is in the past.
    job.reborrow()
        .init_schedule()
        .set_periodic(SchedulingPeriod::Annually);
    let registration = || JobRegistration::read(job.reborrow_as_reader()).unwrap();
    let stage = "schedule-test-stage";
    for token in ["schedule-a", "schedule-b"] {
        tokens
            .insert_one(
                doc! {"_id":token_hash(token),"owner":{"clientPowerboxOffer":{"sessionId":stage}}},
            )
            .await
            .unwrap();
    }
    assert!(repo
        .register_job(grain, registration(), "wrong-stage", "schedule-a")
        .await
        .is_err());
    jobs.insert_many((0..50).map(|n| doc! {"_id":format!("schedule-old-{n}"),"grainId":grain}))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        repo.register_job(grain, registration(), stage, "schedule-a"),
        repo.register_job(grain, registration(), stage, "schedule-b")
    );
    assert!(matches!(
        (a, b),
        (Ok(()), Err(Error::Invalid(_))) | (Err(Error::Invalid(_)), Ok(()))
    ));
    assert_eq!(
        jobs.count_documents(doc! {"grainId":grain}).await.unwrap(),
        51
    );
    let job = jobs
        .find_one(doc! {"grainId":grain,"period":"yearly"})
        .await
        .unwrap()
        .unwrap();
    let hash = token_hash(job.get_str("callback").unwrap());
    assert!(tokens
        .find_one(doc! {"_id":hash,"owner":{"frontend":Bson::Null}})
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        tokens
            .count_documents(doc! {"owner.clientPowerboxOffer.sessionId":stage})
            .await
            .unwrap(),
        0
    );

    // Fail both the commit acknowledgement and the subsequent staging cleanup.
    // The RPC caller must still receive the uncertain commit outcome.
    let token = "schedule-unknown";
    jobs.delete_one(doc! {"_id":"schedule-old-0"})
        .await
        .unwrap();
    tokens
        .insert_one(
            doc! {"_id":token_hash(token),"owner":{"clientPowerboxOffer":{"sessionId":stage}}},
        )
        .await
        .unwrap();
    let admin = repo.db.client().database("admin");
    admin.run_command(doc! {"configureFailPoint":"failCommand","mode":"alwaysOn","data":{
        "failCommands":["commitTransaction","delete"],"errorCode":1,"errorLabels":["UnknownTransactionCommitResult"]
    }}).await.unwrap();
    let outcome = repo.register_job(grain, registration(), stage, token).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    let Err(Error::Storage(failure)) = outcome else {
        panic!("expected uncertain commit")
    };
    assert_eq!(failure.operation, "transaction.commit");
    assert_eq!(
        failure.kind,
        super::error::StorageFailureKind::CommitUnknown
    );
}

async fn exercise_background_activity(repo: &Repository) {
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let notices = repo.db.collection::<Document>("notifications");
    let subscriptions = repo.db.collection::<Document>("activitySubscriptions");
    let grain = "background-permissions";
    grains.insert_one(doc!{"_id":grain,"userId":"activity-owner","private":true,"ownerSeenAllActivity":true,
        "cachedViewInfo":{"permissions":[{"name":"read"}],"eventTypes":[{"notifySubscribers":true,
            "requiredPermission":{"permissionIndex":0},"verbPhrase":{"defaultText":"changed"}}]}}).await.unwrap();
    for (account, granted) in [("background-allowed", true), ("background-denied", false)] {
        let role = if granted {
            doc! {"allAccess":Bson::Null}
        } else {
            doc! {"none":Bson::Null}
        };
        tokens
            .insert_one(
                doc! {"_id":account,"grainId":grain,"accountId":"activity-owner","roleAssignment":role,
                "owner":{"user":{"accountId":account,"seenAllActivity":true}}},
            )
            .await
            .unwrap();
        subscriptions
            .insert_one(doc! {"grainId":grain,"accountId":account})
            .await
            .unwrap();
    }
    let mut message = capnp::message::Builder::new_default();
    let event =
        message.init_root::<crate::sandstorm_capnp::activity_capnp::activity_event::Builder>();
    let event = GrainActivity::read(event.into_reader(), 0).unwrap();
    let legacy_group = doc! {"grainId":grain,"userId":"background-allowed","path":"","eventType":0};
    for id in ["old-notice-a", "old-notice-b"] {
        let mut notice = legacy_group.clone();
        notice.insert("_id", id);
        notice.insert("count", 1);
        notices.insert_one(notice).await.unwrap();
    }
    // First deliveries to the same group must converge even when they race.
    let results =
        futures::future::join_all((0..4).map(|_| repo.record_activity(grain, &event, None))).await;
    for result in results {
        result.unwrap();
    }
    assert_eq!(
        notices
            .count_documents(doc! {"grainId":grain})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        notices
            .find_one(doc! {"_id":"old-notice-a"})
            .await
            .unwrap()
            .unwrap()
            .get_i32("count")
            .unwrap(),
        5
    );
    let mut filter = legacy_group.clone();
    for field in ["initiatingAccount", "initiatorAnonymous", "threadPath"] {
        filter.insert(field, doc! {"$exists":false});
    }
    let plan = repo
        .db
        .run_command(doc! {"explain":{"find":"notifications","filter":filter,
        "sort":{"nativeBackgroundGroup":-1,"_id":1},"limit":1},"verbosity":"executionStats"})
        .await
        .unwrap();
    let stats = plan.get_document("executionStats").unwrap();
    assert_eq!(stats.get_i32("nReturned").unwrap(), 1);
    assert!(stats.get_i32("totalKeysExamined").unwrap() > 0);
    assert!(stats.get_i32("totalDocsExamined").unwrap() <= 2);
    let session_rows = (0..300).map(|i| {
        let mut row = legacy_group.clone();
        row.extend(doc! {"initiatingAccount":format!("actor-{i}"), "nativeSessionGroup":true});
        row
    });
    notices.insert_many(session_rows).await.unwrap();
    let mut session_filter = legacy_group.clone();
    session_filter.extend(doc! {"initiatingAccount":"actor-100","initiatorAnonymous":{"$exists":false},"threadPath":{"$exists":false}});
    let plan = repo
        .db
        .run_command(
            doc! {"explain":{"find":"notifications","filter":session_filter,
            "sort":{"nativeSessionGroup":-1,"_id":1},"limit":1},"verbosity":"executionStats"},
        )
        .await
        .unwrap();
    let stats = plan.get_document("executionStats").unwrap();
    assert_eq!(stats.get_i32("nReturned").unwrap(), 1);
    assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 1);
    assert_eq!(stats.get_i32("totalKeysExamined").unwrap(), 1);
    let stages = serde_json::to_string(&stats.get_document("executionStages").unwrap()).unwrap();
    assert!(!stages.contains(r#""stage":"SORT""#));
    assert!(tokens
        .find_one(doc! {"_id":"background-allowed","owner.user.seenAllActivity":{"$exists":false}})
        .await
        .unwrap()
        .is_some());
    assert!(tokens
        .find_one(doc! {"_id":"background-denied","owner.user.seenAllActivity":true})
        .await
        .unwrap()
        .is_some());
    grains
        .update_one(
            doc! {"_id":grain},
            doc! {"$set":{"cachedViewInfo.eventTypes.0.obsolete":true}},
        )
        .await
        .unwrap();
    repo.record_activity(grain, &event, None).await.unwrap();
    assert_eq!(
        notices
            .count_documents(doc! {"grainId":grain,"count":4})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repo.activity_type_is_current(grain, 0, 0).await.unwrap(),
        Some(false)
    );
    assert!(matches!(
        repo.activity_type_is_current(grain, 1, 0).await,
        Err(Error::Invalid(_))
    ));
    grains
        .update_one(
            doc! {"_id":grain},
            doc! {"$set":{"cachedViewInfo.eventTypes":[{"suppressUnread":true}]}},
        )
        .await
        .unwrap();
    let before = grains.find_one(doc! {"_id":grain}).await.unwrap();
    repo.record_activity(grain, &event, None).await.unwrap();
    assert_eq!(grains.find_one(doc! {"_id":grain}).await.unwrap(), before);
}

async fn exercise_interrupted_handle_drop(repo: &Repository) {
    let tokens = repo.db.collection::<Document>("apiTokens");
    let notices = repo.db.collection::<Document>("notifications");
    let wake_id = token_hash("wake-token");
    let handle_id = token_hash("handle-token");
    tokens.insert_many([
        doc! {"_id":&handle_id, "owner":{"grain":{"grainId":"holder"}}, "frontendRef":{"notificationHandle":"saved-handle"}},
        doc! {"_id":&wake_id, "grainId":"source", "owner":{"frontend":Bson::Null}, "objectId":{"wakeLockNotification":7}}
    ]).await.unwrap();
    notices
        .insert_one(doc! {"_id":"saved-handle","grainId":"source","ongoing":"wake-token"})
        .await
        .unwrap();

    assert!(repo
        .drop_driver("other", "handle-token")
        .await
        .unwrap()
        .is_none());
    // A matching ID alone does not prove that this notice owns a wake token.
    for replacement in [
        doc! {"grainId":"wrong"},
        doc! {"owner":{"grain":{"grainId":"holder"}}},
        doc! {"objectId":{"appRef":"wrong kind"}},
    ] {
        let original = tokens
            .find_one_and_update(doc! {"_id":&wake_id}, doc! {"$set":replacement})
            .await
            .unwrap()
            .unwrap();
        assert!(repo.drop_driver("holder", "handle-token").await.is_err());
        assert!(notices
            .find_one(doc! {"_id":"saved-handle"})
            .await
            .unwrap()
            .is_some());
        assert!(tokens
            .find_one(doc! {"_id":&handle_id})
            .await
            .unwrap()
            .is_some());
        tokens
            .replace_one(doc! {"_id":&wake_id}, original)
            .await
            .unwrap();
    }
    let release = repo
        .drop_driver("holder", "handle-token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(release.id, 7);
    // Repeating the drop is harmless. The worker can recover without the handle.
    assert!(repo
        .drop_driver("holder", "handle-token")
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .pending_wake_releases()
        .await
        .unwrap()
        .contains(&release));
    repo.finish_wake_release(&release).await.unwrap();
    assert!(!repo
        .pending_wake_releases()
        .await
        .unwrap()
        .contains(&release));
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":{"$in":[handle_id,wake_id]}})
            .await
            .unwrap(),
        0
    );
    assert!(notices
        .find_one(doc! {"_id":"saved-handle"})
        .await
        .unwrap()
        .is_none());

    // An unsaved live handle releases an ongoing notice through the same durable queue.
    let unsaved = WakeLock {
        grain: "source".into(),
        id: 8,
        token: "unsaved-wake-token".into(),
    };
    let id = token_hash(&unsaved.token);
    tokens
        .insert_one(
            doc! {"_id":&id,"grainId":&unsaved.grain,"owner":{"frontend":Bson::Null},
            "objectId":{"wakeLockNotification":8}},
        )
        .await
        .unwrap();
    notices
        .insert_one(doc! {"_id":"unsaved-notice","grainId":&unsaved.grain,"ongoing":&unsaved.token})
        .await
        .unwrap();
    let admin = repo.db.client().database("admin");
    // Lose a release attempt before the wake can be queued. No caller remains to retry it.
    admin
        .run_command(
            doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{
                "failCommands":["findAndModify"],"errorCode":1,"errorLabels":["RetryableWriteError"]
            }},
        )
        .await
        .unwrap();
    for _ in 0..2 {
        repo.release_unsaved_notification("unsaved-notice")
            .await
            .unwrap();
    }
    assert!(repo
        .pending_wake_releases()
        .await
        .unwrap()
        .contains(&unsaved));
    assert_eq!(tokens.count_documents(doc! {"_id":id}).await.unwrap(), 0);
    assert_eq!(
        notices
            .count_documents(doc! {"_id":"unsaved-notice"})
            .await
            .unwrap(),
        0
    );
    repo.finish_wake_release(&unsaved).await.unwrap();

    // The commit runs, but neither acknowledgement tells the live handle it succeeded.
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":"uncertain-handle-holder"})
        .await
        .unwrap();
    let key = "uncertain-handle";
    notices.insert_one(doc! {"_id":key}).await.unwrap();
    let request = "uncertain-request";
    tokens
        .insert_one(
            doc! {"_id":token_hash(request),"frontendRef":{"notificationHandle":key},
            "owner":{"clientPowerboxRequest":{"sessionId":"requester"}}},
        )
        .await
        .unwrap();
    let token = doc! {"_id":token_hash("uncertain-save"),"frontendRef":{"notificationHandle":key},
    "owner":{"grain":{"grainId":"uncertain-handle-holder"}}};
    admin.run_command(doc! {"configureFailPoint":"failCommand","mode":"alwaysOn","data":{
        "failCommands":["commitTransaction"],"writeConcernError":{"code":64,"errmsg":"uncertain acknowledgement"},
        "errorLabels":["UnknownTransactionCommitResult"]
    }}).await.unwrap();
    let outcome = repo.insert_checked_grant(&token, None).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    assert!(
        matches!(outcome, Err(Error::Storage(e)) if e.kind == super::error::StorageFailureKind::CommitUnknown)
    );
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":token_hash("uncertain-save")})
            .await
            .unwrap(),
        1
    );
    repo.release_unsaved_notification(key).await.unwrap();
    assert_eq!(notices.count_documents(doc! {"_id":key}).await.unwrap(), 1);
    repo.drop_driver("uncertain-handle-holder", "uncertain-save")
        .await
        .unwrap();
    repo.discard_powerbox_grant("requester", request)
        .await
        .unwrap();
    assert_eq!(notices.count_documents(doc! {"_id":key}).await.unwrap(), 0);
    assert!(repo.insert_checked_grant(&token, None).await.is_err());
}

async fn exercise_notifications(repo: &Repository, session: &crate::session::Session) {
    let notices = repo.db.collection::<Document>("notifications");
    notices
        .insert_many([
            doc! {"_id":"native-read","userId":"alice","isUnread":true,"timestamp":DateTime::now()},
            doc! {"_id":"native-dismiss","userId":"alice","isUnread":true},
            doc! {"_id":"foreign-notice","userId":"profile-bob","isUnread":true},
            doc! {"_id":"package-cleanup","userId":"alice","appUpdates":{}},
            doc! {"_id":"ongoing-cleanup","userId":"alice","ongoing":"backend-capability"},
        ])
        .await
        .unwrap();
    assert!(matches!(
        repo.mark_notification_read(&session.token, "").await,
        Err(Error::Invalid(_))
    ));
    assert!(notices
        .find_one(doc! {"_id":"native-read"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    session
        .mark_notification_read("foreign-notice")
        .await
        .unwrap();
    session
        .mark_notification_read("missing-notice")
        .await
        .unwrap();
    assert!(notices
        .find_one(doc! {"_id":"foreign-notice"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    let mut page = session.notification_list_watch();
    let (before, _) = page.notifications(0, false).await.unwrap();
    assert!(before.iter().any(|n| n.key == "native-read" && n.unread));
    session.mark_notification_read("native-read").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (rows, _) = page.notifications(0, false).await.unwrap();
            if rows.iter().any(|n| n.key == "native-read" && !n.unread) {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        repo.dismiss_notification(&session.token, "foreign-notice")
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        repo.dismiss_notification(&session.token, "missing-notice")
            .await
            .unwrap_err(),
        Error::NotFound
    );
    // The final authority update can conflict after the notice was deleted in the transaction.
    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},
        "data":{"failCommands":["update"],"errorCode":112,"errorLabels":["TransientTransactionError"]}
    }).await.unwrap();
    session
        .dismiss_notification("native-dismiss")
        .await
        .unwrap();
    assert!(notices
        .find_one(doc! {"_id":"native-dismiss"})
        .await
        .unwrap()
        .is_none());
    repo.dismiss_notification(&session.token, "package-cleanup")
        .await
        .unwrap();
    // The shell can acknowledge a user's dismissal while the backend is offline.
    let secret = "dismiss-without-supervisor";
    let wake_id = token_hash(secret);
    let tokens = repo.db.collection::<Document>("apiTokens");
    tokens
        .insert_one(
            doc! {"_id":&wake_id,"owner":{"frontend":Bson::Null},"grainId":"provider",
            "objectId":{"wakeLockNotification":7}},
        )
        .await
        .unwrap();
    notices
        .insert_one(
            doc! {"_id":"dismiss-live-wake","userId":"alice","ongoing":secret,
            "grainId":"provider"},
        )
        .await
        .unwrap();
    let releases = repo.db.collection::<Document>("rustShellWakeReleases");
    releases.insert_one(doc! {"_id":&wake_id}).await.unwrap();
    session
        .dismiss_notification("dismiss-live-wake")
        .await
        .unwrap();
    assert!(notices
        .find_one(doc! {"_id":"dismiss-live-wake"})
        .await
        .unwrap()
        .is_none());
    assert!(tokens
        .find_one(doc! {"_id":&wake_id})
        .await
        .unwrap()
        .is_none());
    let queued = releases
        .find_one(doc! {"_id":&wake_id})
        .await
        .unwrap()
        .unwrap();
    assert!(queued.get_bool("cancel").unwrap());
    assert_eq!(queued.get_str("token").unwrap(), secret);
    assert_eq!(queued.get_str("grain").unwrap(), "provider");
    assert_eq!(queued.get_i64("id").unwrap(), 7);
    // A malformed ongoing notice cannot be discarded without resolving its wake lock.
    assert!(session
        .dismiss_notification("ongoing-cleanup")
        .await
        .is_err());
    assert!(notices
        .find_one(doc! {"_id":"ongoing-cleanup"})
        .await
        .unwrap()
        .is_some());
    Box::pin(exercise_interrupted_handle_drop(repo)).await;
    notices
        .insert_many(
            (0..105)
                .map(|i| doc! {"_id":format!("page-notice-{i}"),"userId":"alice","isUnread":true}),
        )
        .await
        .unwrap();
    notices
        .insert_one(doc! {"_id":"old-read-notice","userId":"alice"})
        .await
        .unwrap();
    session.mark_all_notifications_read().await.unwrap();
    assert!(notices
        .find_one(doc! {"_id":"old-read-notice","isUnread":{"$exists":false}})
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        notices
            .count_documents(doc! {"userId":"alice","isUnread":true})
            .await
            .unwrap(),
        0
    );
    assert!(notices
        .find_one(doc! {"_id":"foreign-notice"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    // Notification writes must conflict with revocation, even though the user
    // document is not the mutation's primary target.
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (transaction, _) = write.parts();
    notices
        .update_one(doc! {"_id":"native-read"}, doc! {"$set":{"isUnread":true}})
        .session(&mut *transaction)
        .await
        .unwrap();
    let users = repo.db.collection::<Document>("users");
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(write.finish(Ok(())).await.is_err());
    assert!(!notices
        .find_one(doc! {"_id":"native-read"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    assert!(matches!(
        repo.mark_notification_read(&session.token, "native-read")
            .await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.mark_all_notifications_read(&session.token).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.dismiss_notification(&session.token, "native-read")
            .await,
        Err(Error::Unauthorized)
    ));
    users.update_one(doc!{"_id":"alice"},doc!{"$set":{"services.resume.loginTokens":[{"hashedToken":"login","when":DateTime::now()}]}}).await.unwrap();
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn native_tls() {
    let (_dir, _mongo, repo) = super::test_replica::fixture().await;
    let settings = repo.db.collection::<Document>("settings");
    let mut changes = repo.tls_changes.subscribe();
    tokio::time::timeout(
        Duration::from_secs(10),
        changes.wait_for(|state| state.ready),
    )
    .await
    .unwrap()
    .unwrap();
    let absent = repo.tls_keys("").await.unwrap();
    assert!(absent.key.is_empty());
    assert!(!absent.version.is_empty());
    let waiting = repo.tls_keys(&absent.version);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut waiting)
            .await
            .is_err()
    );
    settings
        .insert_one(doc! {"_id":"tlsKeys","value":{"key":"key1","certChain":"cert1"}})
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), &mut waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.key, "key1");
    assert_eq!(first.cert_chain, "cert1");
    settings
        .update_one(
            doc! {"_id":"tlsKeys"},
            doc! {"$set":{"value.certChain":"cert2"}},
        )
        .await
        .unwrap();
    let rotated = repo.tls_keys(&first.version).await.unwrap();
    assert_ne!(rotated.version, first.version);
    assert_eq!(rotated.cert_chain, "cert2");
    settings
        .update_one(doc! {"_id":"tlsKeys"}, doc! {"$unset":{"value.key":""}})
        .await
        .unwrap();
    assert!(matches!(repo.tls_keys(" ").await, Err(Error::Unavailable)));
    settings.delete_one(doc! {"_id":"tlsKeys"}).await.unwrap();
    let removed = repo.tls_keys(&rotated.version).await.unwrap();
    assert!(removed.key.is_empty());
    assert_eq!(removed.version, absent.version);
}

async fn exercise_images(repo: &Repository) {
    use mongodb::bson::{spec::BinarySubtype, Binary};
    let assets = repo.db.collection::<Document>("staticAssets");
    for (id, mime, encoding, refcount) in [
        ("icon-svg", "image/svg+xml; charset=utf-8", "gzip", 1),
        ("icon-html", "text/html", "", 1),
        ("icon-deleted", "image/png", "", 0),
        ("icon-encoding", "image/png", "br", 1),
        ("icon-jpeg", "image/jpeg", "", 1),
    ] {
        assets
            .insert_one(
                doc! {"_id":id,"mimeType":mime,"encoding":encoding,"refcount":refcount,
                "content":Binary{subtype:BinarySubtype::Generic,bytes:vec![1,2,3]}},
            )
            .await
            .unwrap();
    }
    let svg = repo
        .image_asset("icon-svg", ImageKind::Icon)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(svg.mime_type, "image/svg+xml");
    assert!(svg.gzip);
    assert_eq!(svg.content, vec![1, 2, 3]);
    assert!(repo
        .image_asset("icon-svg", ImageKind::Avatar)
        .await
        .unwrap()
        .is_none());
    for id in ["icon-html", "icon-deleted", "icon-encoding", "missing"] {
        assert!(repo
            .image_asset(id, ImageKind::Icon)
            .await
            .unwrap()
            .is_none());
    }
    assert!(repo
        .image_asset("icon-jpeg", ImageKind::Icon)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        repo.icon(
            "app",
            Some(&doc! {"assetId":"normal", "assetId2xDpi":"retina"}),
            true
        ),
        "/image-assets/retina"
    );
    assert_eq!(
        repo.icon("app", Some(&doc! {"assetId":"a/b"}), false),
        "/image-assets/a%2Fb"
    );
    repo.db
        .collection::<Document>("packages")
        .update_one(
            doc! {"_id":"pkg"},
            doc! {"$set":{"manifest.metadata.icons.appGrid":{"assetId":"icon-svg"}}},
        )
        .await
        .unwrap();
    let apps = repo.list_apps(&"a".repeat(64), 0, "").await.unwrap();
    assert!(apps
        .actions
        .iter()
        .any(|app| app.icon_src == "/image-assets/icon-svg"));
}

async fn exercise_notification_details(repo: &Repository, session: &crate::session::Session) {
    use crate::read_model::NotificationDetails;
    let notices = repo.db.collection::<Document>("notifications");
    let users = repo.db.collection::<Document>("users");
    notices.insert_many([
        doc! {"_id":"native-stats","userId":"alice","admin":{"type":"reportStats"}},
        doc! {"_id":"other-stats","userId":"bob","admin":{"type":"reportStats"}},
        doc! {"_id":"native-referrals","userId":"alice","referral":true},
        doc! {"_id":"native-identity","userId":"alice","identityChanges":true},
        doc! {"_id":"wrong-kind","userId":"alice","grainId":"owned","admin":{"type":"reportStats"}},
    ]).await.unwrap();
    assert!(matches!(
        repo.notification_details(&session.token, "other-stats")
            .await,
        Err(Error::NotFound)
    ));
    // Imported BSON values must pass the same strict admin check as the admin console.
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$set":{"isAdmin":"false"}})
        .await
        .unwrap();
    assert!(matches!(
        repo.notification_details(&session.token, "native-stats")
            .await,
        Err(Error::AdminRequired)
    ));
    assert!(matches!(
        repo.set_statistics_reporting(&session.token, "native-stats", true)
            .await,
        Err(Error::AdminRequired)
    ));
    assert!(matches!(
        session
            .notification_details("native-identity")
            .await
            .unwrap(),
        NotificationDetails::Identity
    ));
    users.insert_many([
        doc! {"_id":"ref-pending","type":"account","referredBy":"alice","profile":{"name":"Pending person","picture":"pic"}},
        doc! {"_id":"ref-completed","referredBy":"alice","referredByComplete":true,"profile":{"name":"Completed person"}},
        doc! {"_id":"ref-foreign","type":"account","referredBy":"bob","profile":{"name":"Foreign person"}},
    ]).await.unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"referredAccountIds":["ref-completed","ref-completed"]}},
        )
        .await
        .unwrap();
    let NotificationDetails::Referrals {
        enabled,
        pending,
        completed,
    } = session
        .notification_details("native-referrals")
        .await
        .unwrap()
    else {
        panic!("referrals expected")
    };
    assert!(enabled);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].name, "Pending person");
    assert_eq!(pending[0].picture_url, "/profile-picture/pic");
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].name, "Completed person");
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$set":{"isAdmin":true}})
        .await
        .unwrap();
    let timestamp = DateTime::from_millis(1_700_000_000_000);
    repo.db.collection::<Document>("activityStats").insert_one(doc! {"_id":"stats-private-id","timestamp":timestamp,"daily":{"users":2,"apps":["app"]}}).await.unwrap();
    let NotificationDetails::Statistics { enabled, sample } =
        session.notification_details("native-stats").await.unwrap()
    else {
        panic!("stats expected")
    };
    assert_eq!(enabled, None);
    let sample: serde_json::Value = serde_json::from_str(&sample).unwrap();
    assert!(sample.get("_id").is_none());
    assert_eq!(sample["timestamp"], "2023-11-14T22:13:20.000Z");
    assert_eq!(sample["daily"]["users"], 2);
    for key in ["native-identity", "wrong-kind"] {
        assert!(matches!(
            repo.set_statistics_reporting(&session.token, key, true)
                .await,
            Err(Error::Invalid(_))
        ));
    }
    assert!(matches!(
        repo.set_statistics_reporting(&session.token, "other-stats", true)
            .await,
        Err(Error::NotFound)
    ));
    let saved = session
        .set_statistics_reporting("native-stats", false)
        .await
        .unwrap();
    assert_eq!(saved.enabled, Some(false));
    assert_eq!(
        notices
            .count_documents(doc! {"admin.type":"reportStats"})
            .await
            .unwrap(),
        0
    );
    assert!(notices
        .find_one(doc! {"_id":"native-identity"})
        .await
        .unwrap()
        .is_some());
    assert!(!repo
        .find("settings", doc! {"_id":"reportStats"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("value")
        .unwrap());
    assert!(matches!(
        repo.set_statistics_reporting(&session.token, "native-stats", true)
            .await,
        Err(Error::NotFound)
    ));
    // A demotion races with the same guarded user write as revocation.
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (transaction, _) = write.parts();
    repo.db
        .collection::<Document>("settings")
        .update_one(doc! {"_id":"reportStats"}, doc! {"$set":{"value":true}})
        .session(&mut *transaction)
        .await
        .unwrap();
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$unset":{"isAdmin":""}})
        .await
        .unwrap();
    assert!(write.finish(Ok(())).await.is_err());
    assert!(!repo
        .find("settings", doc! {"_id":"reportStats"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("value")
        .unwrap());
}

async fn exercise_grain_management(repo: &Repository, session: &crate::session::Session) {
    use crate::read_model::GrainState;
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let now = DateTime::now();
    grains.insert_many([
        doc! {"_id":"restore-owned","userId":"alice","title":"Restore owned","appId":"app","trashed":now},
        doc! {"_id":"restore-shared","userId":"bob","title":"Private owner title","trashed":now,"suspended":true},
        doc! {"_id":"restore-private","userId":"bob","trashed":now},
    ]).await.unwrap();
    for (id, grain, account, trashed) in [
        ("restore-self", "restore-owned", "alice", true),
        ("restore-other", "restore-owned", "bob", true),
        ("restore-share1", "restore-shared", "alice", true),
        ("restore-share2", "restore-shared", "alice", false),
        ("restore-share-other", "restore-shared", "charlie", true),
    ] {
        let mut token = doc! {"_id":id,"grainId":grain,"accountId":"bob","created":now,"owner":{"user":{"accountId":account,"title":"Personal restore title","denormalizedGrainMetadata":{"appId":"app"}}}};
        if trashed {
            token.insert("trashed", now);
        }
        tokens.insert_one(token).await.unwrap();
    }
    tokens.insert_one(doc! {"_id":"restore-object","grainId":"object-only","objectId":{},"trashed":now,"owner":{"user":{"accountId":"alice"}}}).await.unwrap();
    assert_eq!(
        session.grain_state("restore-owned").await.unwrap(),
        GrainState::Trashed
    );
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::Active
    );
    // A recipient can distinguish the owner's Trash from their own, but
    // an expired grant or a stranger's grain conveys no owner status.
    grains
        .update_one(
            doc! {"_id":"restore-shared"},
            doc! {"$unset":{"suspended":1}},
        )
        .await
        .unwrap();
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::OwnerTrashed
    );
    tokens
        .update_one(doc! {"_id":"restore-share2"}, doc! {"$set":{"expires":now}})
        .await
        .unwrap();
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::Active
    );
    tokens
        .update_one(doc! {"_id":"restore-share2"}, doc! {"$unset":{"expires":1}})
        .await
        .unwrap();
    // A saved link can outlive its parent without conveying access.
    tokens
        .insert_one(
            doc! {"_id":"restore-parent","grainId":"restore-shared","accountId":"bob",
            "owner":{"webkey":null},"roleAssignment":{"allAccess":null}},
        )
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":"restore-share2"},
            doc! {"$set":{"parentToken":"restore-parent"}},
        )
        .await
        .unwrap();
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::OwnerTrashed
    );
    tokens
        .update_one(
            doc! {"_id":"restore-parent"},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::Active
    );
    grains
        .update_one(
            doc! {"_id":"restore-shared"},
            doc! {"$set":{"suspended":true}},
        )
        .await
        .unwrap();
    for id in ["restore-private", "object-only", "missing"] {
        assert_eq!(
            session.grain_state(id).await.unwrap(),
            GrainState::Unavailable
        );
        assert!(matches!(
            repo.restore_grain(&session.token, id).await,
            Err(Error::GrainUnavailable)
        ));
    }
    for id in ["", "$bad", "bad/id"] {
        assert!(matches!(
            repo.restore_grain(&session.token, id).await,
            Err(Error::Invalid(_))
        ));
    }
    let mut root = session.root_watch();
    let before = root.snapshot(None).await.unwrap();
    session.restore_grain("restore-owned").await.unwrap();
    assert_eq!(
        session.grain_state("restore-owned").await.unwrap(),
        GrainState::Active
    );
    assert!(!tokens
        .find_one(doc! {"_id":"restore-self"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    assert!(tokens
        .find_one(doc! {"_id":"restore-other"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    let changed =
        tokio::time::timeout(Duration::from_secs(5), root.snapshot(Some(&before.version)))
            .await
            .unwrap()
            .unwrap();
    assert!(changed.grains.iter().any(|g| g.key == "restore-owned"));
    // Repeating an already-completed restore is a harmless no-op.
    session.restore_grain("restore-owned").await.unwrap();
    tokens
        .update_many(
            doc! {"grainId":"restore-shared","owner.user.accountId":"alice"},
            doc! {"$set":{"trashed":now,"revoked":true,"suspended":true}},
        )
        .await
        .unwrap();
    assert_eq!(
        session.grain_state("restore-shared").await.unwrap(),
        GrainState::Trashed
    );
    session.restore_grain("restore-shared").await.unwrap();
    let mine = tokens
        .find_one(doc! {"_id":"restore-share1"})
        .await
        .unwrap()
        .unwrap();
    assert!(!mine.contains_key("trashed"));
    assert!(mine.get_bool("revoked").unwrap() && mine.get_bool("suspended").unwrap());
    assert_eq!(
        super::presentation::string(&mine, "owner.user.title"),
        "Personal restore title"
    );
    assert!(grains
        .find_one(doc! {"_id":"restore-shared"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    assert!(tokens
        .find_one(doc! {"_id":"restore-share-other"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    assert!(!session
        .root_watch()
        .snapshot(None)
        .await
        .unwrap()
        .grains
        .iter()
        .any(|g| g.key == "restore-shared"));
    let users = repo.db.collection::<Document>("users");
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.grain_state(&session.token, "restore-owned").await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.restore_grain(&session.token, "restore-owned").await,
        Err(Error::Unauthorized)
    ));
    users.update_one(doc! {"_id":"alice"},doc! {"$set":{"services.resume.loginTokens":[{"hashedToken":"login","when":DateTime::now()}]}}).await.unwrap();
}

#[tokio::test]
#[ignore = "owns an isolated mongod replica set"]
async fn restored_grain_waits_for_its_own_shutdown_generation() {
    let (_dir, _mongod, repo) = super::test_replica::fixture().await;
    let login = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    repo.db.collection::<Document>("packages").insert_one(doc! {
        "_id":"pkg", "appId":"app", "status":"ready", "manifest":{"continueCommand":{"argv":["/app"]}}
    }).await.unwrap();
    repo.db.collection::<Document>("grains").insert_one(doc! {
        "_id":"trash-owned", "userId":owner, "appId":"app", "packageId":"pkg", "publicId":"trash-fence"
    }).await.unwrap();
    assert_eq!(
        repo.published_grain("trash-fence")
            .await
            .unwrap()
            .generation,
        0
    );
    let first = super::UpgradeShutdown {
        grain: "trash-owned".into(),
        generation: 1,
    };
    let second = super::UpgradeShutdown {
        grain: "trash-owned".into(),
        generation: 2,
    };
    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},
        "data":{"failCommands":["update"],"errorCode":112,"errorLabels":["TransientTransactionError"]}
    }).await.unwrap();
    repo.trash_grain(&login, "trash-owned").await.unwrap();
    repo.restore_grain(&login, "trash-owned").await.unwrap();
    assert!(repo.upgrade_pending(&first).await.unwrap());
    assert!(matches!(
        repo.published_grain("trash-fence").await,
        Err(Error::Invalid(_)) | Err(Error::GrainUnavailable)
    ));
    repo.trash_grain(&login, "trash-owned").await.unwrap();
    repo.restore_grain(&login, "trash-owned").await.unwrap();
    repo.finish_upgrade_shutdown(&first).await.unwrap();
    assert!(repo.upgrade_pending(&second).await.unwrap());
    repo.finish_upgrade_shutdown(&second).await.unwrap();
    let launch = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match repo.published_grain("trash-fence").await {
                Ok(launch) => break launch,
                // A snapshot can still see the pending marker just after its removal.
                Err(Error::Invalid("The grain is being upgraded. Try again shortly.")) => {
                    tokio::task::yield_now().await
                }
                Err(err) => panic!("restored grain could not start: {err}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(launch.generation, 2);

    repo.trash_grain(&login, "trash-owned").await.unwrap();
    // Another request can hold the linked session when removal starts.
    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},
        "data":{"failCommands":["findAndModify"],"errorCode":112,"errorLabels":["TransientTransactionError"]}
    }).await.unwrap();
    let deletion = repo
        .remove_grain(&login, "trash-owned")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deletion.grain_id, "trash-owned");
    assert_eq!(repo.grain_deletion_page(None).await.unwrap().jobs.len(), 1);
}

async fn exercise_trash(repo: &Repository, session: &crate::session::Session) {
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let sessions = repo.db.collection::<Document>("sessions");
    grains
        .insert_many([
            doc! {"_id":"trash-owned","userId":"alice","title":"Owned"},
            doc! {"_id":"trash-shared","userId":"bob","title":"Owner title"},
            doc! {"_id":"trash-private","userId":"bob"},
        ])
        .await
        .unwrap();
    for (id, grain, recipient) in [
        ("trash-self", "trash-owned", "alice"),
        ("trash-other", "trash-owned", "bob"),
        ("trash-mine1", "trash-shared", "alice"),
        ("trash-mine2", "trash-shared", "alice"),
        ("trash-theirs", "trash-shared", "charlie"),
    ] {
        tokens
            .insert_one(
                doc! {"_id":id,"grainId":grain,"revoked":true,"suspended":true,
                "owner":{"user":{"accountId":recipient,"title":"Personal title"}}},
            )
            .await
            .unwrap();
    }
    sessions.insert_many([
        doc! {"_id":"trash-owner-session","grainId":"trash-owned","userId":"alice","rustShellSession":true},
        doc! {"_id":"trash-anon-session","grainId":"trash-owned"},
        doc! {"_id":"trash-recipient-session","grainId":"trash-shared","userId":"alice","rustShellSession":true},
        doc! {"_id":"trash-legacy-session","grainId":"trash-shared","userId":"alice"},
        doc! {"_id":"trash-other-session","grainId":"trash-shared","userId":"charlie","rustShellSession":true},
        doc! {"_id":"trash-unrelated-session","grainId":"trash-private","userId":"alice","rustShellSession":true},
    ]).await.unwrap();
    for id in ["missing", "trash-private"] {
        assert!(matches!(
            repo.trash_grain(&session.token, id).await,
            Err(Error::GrainUnavailable)
        ));
    }
    assert!(matches!(
        repo.trash_grain(&session.token, "../invalid").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        repo.trash_grain(&"f".repeat(64), "trash-owned").await,
        Err(Error::Unauthorized)
    ));
    // Recipients need no backend connection; their owner and other sessions survive.
    session.trash_grain("trash-shared").await.unwrap();
    assert!(!grains
        .find_one(doc! {"_id":"trash-shared"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    assert!(sessions
        .find_one(doc! {"_id":"trash-recipient-session"})
        .await
        .unwrap()
        .is_none());
    for id in [
        "trash-legacy-session",
        "trash-other-session",
        "trash-unrelated-session",
    ] {
        assert!(sessions.find_one(doc! {"_id":id}).await.unwrap().is_some());
    }
    for id in ["trash-mine1", "trash-mine2"] {
        let token = tokens.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(token.contains_key("trashed"));
        assert!(token.get_bool("revoked").unwrap() && token.get_bool("suspended").unwrap());
        assert_eq!(
            super::presentation::string(&token, "owner.user.title"),
            "Personal title"
        );
    }
    assert!(!tokens
        .find_one(doc! {"_id":"trash-theirs"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    // No backend is available. The durable worker will finish this shutdown after restart.
    session.trash_grain("trash-owned").await.unwrap();
    let shutdown = super::UpgradeShutdown {
        grain: "trash-owned".into(),
        generation: 1,
    };
    assert!(repo.upgrade_pending(&shutdown).await.unwrap());
    let first = grains
        .find_one(doc! {"_id":"trash-owned"})
        .await
        .unwrap()
        .unwrap()
        .get_datetime("trashed")
        .unwrap()
        .to_owned();
    assert_eq!(
        sessions
            .count_documents(doc! {"grainId":"trash-owned"})
            .await
            .unwrap(),
        0
    );
    assert!(tokens
        .find_one(doc! {"_id":"trash-self"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    assert!(!tokens
        .find_one(doc! {"_id":"trash-other"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    repo.trash_grain(&session.token, "trash-owned")
        .await
        .unwrap();
    assert!(repo.upgrade_pending(&shutdown).await.unwrap());
    assert_eq!(
        *grains
            .find_one(doc! {"_id":"trash-owned"})
            .await
            .unwrap()
            .unwrap()
            .get_datetime("trashed")
            .unwrap(),
        first
    );
    repo.trash_grain(&session.token, "trash-shared")
        .await
        .unwrap();
    assert!(!grains
        .find_one(doc! {"_id":"trash-shared"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("rustUpgradeGeneration"));
    let users = repo.db.collection::<Document>("users");
    session.restore_grain("trash-owned").await.unwrap();
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$set":{"suspended":true}})
        .await
        .unwrap();
    assert!(matches!(
        repo.trash_grain(&session.token, "trash-owned").await,
        Err(Error::Unauthorized)
    ));
    assert!(!grains
        .find_one(doc! {"_id":"trash-owned"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("trashed"));
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$unset":{"suspended":""}})
        .await
        .unwrap();
}

async fn exercise_grain_size(repo: &Repository) {
    let grains = repo.db.collection::<Document>("grains");
    let users = repo.db.collection::<Document>("users");
    let settings = repo.db.collection::<Document>("settings");
    let owner = "size-report-owner";
    let grain = "size-report-grain";
    users
        .insert_one(doc! {"_id":owner,"storageUsage":100,"isAdmin":true})
        .await
        .unwrap();
    grains
        .insert_one(doc! {"_id":grain,"userId":owner,"size":2.0})
        .await
        .unwrap();
    repo.report_grain_size(grain, 5).await.unwrap();
    assert!(grains
        .find_one(doc! {"_id":grain,"size":5})
        .await
        .unwrap()
        .is_some());
    assert!(users
        .find_one(doc! {"_id":owner,"storageUsage":100})
        .await
        .unwrap()
        .is_some());
    settings
        .insert_one(doc! {"_id":"quotaEnabled","value":true})
        .await
        .unwrap();

    grains
        .update_one(doc! {"_id":grain}, doc! {"$unset":{"size":1}})
        .await
        .unwrap();
    repo.report_grain_size(grain, 20).await.unwrap();
    assert!(users
        .find_one(doc! {"_id":owner,"storageUsage":100})
        .await
        .unwrap()
        .is_some());

    // A reconciled local account has established a per-grain baseline.
    users.update_one(doc! {"_id":owner},doc! {"$set":{"rustShellWholeStorage":false,"rustShellStorageEpoch":repo.storage_epoch},"$unset":{"rustShellStoragePending":""}}).await.unwrap();
    // A historical double baseline and concurrent absolute measurements must telescope.
    grains
        .update_one(doc! {"_id":grain}, doc! {"$set":{"size":20.0}})
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        repo.report_grain_size(grain, 40),
        repo.report_grain_size(grain, 60)
    );
    a.unwrap();
    b.unwrap();
    repo.report_grain_size(grain, 10).await.unwrap();
    repo.report_grain_size(grain, 10).await.unwrap();
    assert!(users
        .find_one(doc! {"_id":owner,"storageUsage":90})
        .await
        .unwrap()
        .is_some());

    users
        .update_one(doc! {"_id":owner}, doc! {"$set":{"storageUsage":"invalid"}})
        .await
        .unwrap();
    assert!(repo.report_grain_size(grain, 80).await.is_err());
    assert!(grains
        .find_one(doc! {"_id":grain,"size":10})
        .await
        .unwrap()
        .is_some());
    grains.delete_one(doc! {"_id":grain}).await.unwrap();
    assert!(matches!(
        repo.report_grain_size(grain, 100).await,
        Err(Error::GrainUnavailable)
    ));
    users.delete_one(doc! {"_id":owner}).await.unwrap();
    settings
        .delete_one(doc! {"_id":"quotaEnabled"})
        .await
        .unwrap();
}

async fn exercise_deletion(repo: &Repository, session: &crate::session::Session) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let now = DateTime::now();
    repo.db.collection::<Document>("users").update_one(doc! {"_id":"alice"},doc! {"$set":{"storageUsage":100,"rustShellWholeStorage":false,"rustShellStorageEpoch":repo.storage_epoch,"experiments":{"test":"group"},"loginCredentials":[{"id":"delete-credential"}]}}).await.unwrap();
    grains.insert_many([
        doc! {"_id":"delete-owned","userId":"alice","appId":"delete-app","size":40,"lastUsed":now},
        doc! {"_id":"delete-shared","userId":"bob","title":"Owner data","trashed":now},
        doc! {"_id":"delete-private","userId":"bob","trashed":now},
    ]).await.unwrap();
    repo.db
        .collection::<Document>("packages")
        .insert_one(doc! {"_id":"delete-package","appId":"delete-app","status":"ready"})
        .await
        .unwrap();
    let callback = STANDARD.encode(Sha256::digest(b"scheduled-secret"));
    let records = vec![
        doc! {"_id":"delete-link","grainId":"delete-owned","owner":{"webkey":Bson::Null},"hasApiHost":true},
        doc! {"_id":"delete-legacy","grainId":"delete-owned"},
        doc! {"_id":"delete-outbound","grainId":"different-grain","owner":{"grain":{"grainId":"delete-owned"}},"hasApiHost":true},
        doc! {"_id":"delete-self","grainId":"delete-owned","owner":{"user":{"accountId":"alice"}},"trashed":now},
        doc! {"_id":"delete-other","grainId":"delete-owned","owner":{"user":{"accountId":"bob"}},"trashed":now},
        doc! {"_id":&callback,"grainId":"different-grain","hasApiHost":true},
        doc! {"_id":"delete-mine1","grainId":"delete-shared","owner":{"user":{"accountId":"alice","identityId":"old-identity"}},"trashed":now,"hasApiHost":true},
        doc! {"_id":"delete-mine2","grainId":"delete-shared","owner":{"user":{"accountId":"alice","identityId":"old-identity"}},"trashed":now},
        doc! {"_id":"delete-theirs","grainId":"delete-shared","owner":{"user":{"accountId":"charlie"}},"trashed":now,"hasApiHost":true},
    ];
    for record in &records {
        repo.db.collection::<Document>("apiHosts").insert_one(doc! {"_id":record.get_str("_id").unwrap(),"hash2":STANDARD.encode(Sha256::digest(record.get_str("_id").unwrap().as_bytes()))}).await.unwrap();
    }
    tokens.insert_many(records).await.unwrap();
    for collection in ["sessions", "activitySubscriptions", "scheduledJobs"] {
        repo.db.collection::<Document>(collection).insert_one(doc! {"_id":"delete-related","grainId":"delete-owned","callback":"scheduled-secret"}).await.unwrap();
    }
    assert!(matches!(
        repo.remove_grain(&session.token, "delete-owned").await,
        Err(Error::GrainNotTrashed)
    ));
    assert!(matches!(
        repo.remove_grain(&session.token, "delete-private").await,
        Err(Error::GrainUnavailable)
    ));
    assert!(matches!(
        repo.remove_grain(&"f".repeat(64), "delete-owned").await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.remove_grain(&session.token, "../delete-owned").await,
        Err(Error::Invalid(_))
    ));
    assert!(repo
        .grain_deletion_page(None)
        .await
        .unwrap()
        .jobs
        .is_empty());
    grains
        .update_one(doc! {"_id":"delete-owned"}, doc! {"$set":{"trashed":now}})
        .await
        .unwrap();
    // There is no backend in this fixture. Committed cleanup is durable despite
    // the unconfirmed RPC outcome and must not double-decrement on repetition.
    assert_eq!(
        session.remove_grain("delete-owned").await.unwrap_err().0,
        axum::http::StatusCode::BAD_GATEWAY
    );
    assert!(grains
        .find_one(doc! {"_id":"delete-owned"})
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        repo.remove_grain(&session.token, "delete-owned").await,
        Err(Error::GrainUnavailable)
    ));
    for id in [
        "delete-link",
        "delete-legacy",
        "delete-outbound",
        "delete-self",
        callback.as_str(),
    ] {
        assert!(tokens.find_one(doc! {"_id":id}).await.unwrap().is_none());
    }
    assert!(tokens
        .find_one(doc! {"_id":"delete-other"})
        .await
        .unwrap()
        .is_some());
    for id in ["delete-link", "delete-outbound", callback.as_str()] {
        assert!(repo
            .find("apiHosts", doc! {"_id":id})
            .await
            .unwrap()
            .is_none());
    }
    for collection in ["sessions", "activitySubscriptions", "scheduledJobs"] {
        assert!(repo
            .find(collection, doc! {"_id":"delete-related"})
            .await
            .unwrap()
            .is_none());
    }
    assert_eq!(
        repo.find("users", doc! {"_id":"alice"})
            .await
            .unwrap()
            .unwrap()
            .get_i32("storageUsage")
            .unwrap(),
        60
    );
    assert!(repo
        .find("packages", doc! {"_id":"delete-package"})
        .await
        .unwrap()
        .unwrap()
        .get_bool("shouldCleanup")
        .unwrap());
    let stats = repo
        .find("deleteStats", doc! {"appId":"delete-app"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stats.get_datetime("lastActive").unwrap(), &now);
    assert_eq!(
        stats
            .get_document("experiments")
            .unwrap()
            .get_str("test")
            .unwrap(),
        "group"
    );
    let pending = repo.grain_deletion_page(None).await.unwrap().jobs;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].grain_id, "delete-owned");
    assert_eq!(pending[0].owner_id, "alice");
    // Forgetting a trashed entry leaves a second live grant and its session intact.
    tokens
        .update_one(doc! {"_id":"delete-mine2"}, doc! {"$unset":{"trashed":""}})
        .await
        .unwrap();
    let views = repo.db.collection::<Document>("sessions");
    views.insert_one(doc! {"_id":"recipient-view","grainId":"delete-shared","userId":"alice","rustShellSession":true}).await.unwrap();
    session.remove_grain("delete-shared").await.unwrap();
    assert!(tokens
        .find_one(doc! {"_id":"delete-mine1"})
        .await
        .unwrap()
        .is_none());
    assert!(tokens
        .find_one(doc! {"_id":"delete-mine2"})
        .await
        .unwrap()
        .is_some());
    assert!(views
        .find_one(doc! {"_id":"recipient-view"})
        .await
        .unwrap()
        .is_some());
    assert!(matches!(
        repo.remove_grain(&session.token, "delete-shared").await,
        Err(Error::GrainNotTrashed)
    ));
    tokens
        .update_one(doc! {"_id":"delete-mine2"}, doc! {"$set":{"trashed":now}})
        .await
        .unwrap();
    session.remove_grain("delete-shared").await.unwrap();
    let shared = grains
        .find_one(doc! {"_id":"delete-shared"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shared.get_str("title").unwrap(), "Owner data");
    assert!(views
        .find_one(doc! {"_id":"recipient-view"})
        .await
        .unwrap()
        .is_none());
    let old = shared.get_array("oldUsers").unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(
        old[0].as_document().unwrap().get_str("identityId").unwrap(),
        "old-identity"
    );
    assert_eq!(
        old[0]
            .as_document()
            .unwrap()
            .get_array("credentialIds")
            .unwrap(),
        &vec![Bson::String("delete-credential".into())]
    );
    for id in ["delete-mine1", "delete-mine2"] {
        assert!(tokens.find_one(doc! {"_id":id}).await.unwrap().is_none());
    }
    assert!(repo
        .find("apiHosts", doc! {"_id":"delete-mine1"})
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .find("apiHosts", doc! {"_id":"delete-theirs"})
        .await
        .unwrap()
        .is_some());
    assert!(tokens
        .find_one(doc! {"_id":"delete-theirs"})
        .await
        .unwrap()
        .is_some());
    assert_eq!(repo.grain_deletion_page(None).await.unwrap().jobs.len(), 1);
    repo.finish_grain_delete(&pending[0]).await.unwrap();
    repo.finish_grain_delete(&pending[0]).await.unwrap();
    assert!(repo
        .grain_deletion_page(None)
        .await
        .unwrap()
        .jobs
        .is_empty());
}

#[tokio::test]
#[ignore = "owns a temporary Mongo replica set"]
async fn claimed_backup_streams_while_cleanup_is_pending() {
    // The cleanup worker can be offline or unable to unlink. A committed
    // claim still returns the open archive and leaves cleanup durable.
    let (_mongo_dir, _mongo, repo) = super::test_replica::fixture().await;
    let login = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let session = session_without_bridge(repo.clone(), &login, "Alice Dev Admin").await;
    let owner = repo.authorize(&login).await.unwrap().account_id;
    let backups = repo.db.collection::<Document>("rustShellBackups");
    let id = "test-download";
    backups
        .insert_one(doc! {
            "_id": id, "accountId": owner, "name": "Backup title", "state": "ready",
            "expires": DateTime::from_millis(DateTime::now().timestamp_millis() + 60_000),
        })
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let archive = directory.path().join(id);
    let bytes = b"PK\x03\x04fixture";
    std::fs::write(&archive, bytes).unwrap();
    // Simulate a conflicting account update during the first authorization.
    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},
        "data":{"failCommands":["update"],"errorCode":112,"errorLabels":["TransientTransactionError"]}
    }).await.unwrap();
    let response = crate::backup::download_for_session(&session, directory.path(), id).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename*=UTF-8''Backup%20title.zip"
    );
    assert!(backups
        .find_one(doc! {"_id": id, "state": "cleanup"})
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        crate::backup::download_for_session(&session, directory.path(), id)
            .await
            .status(),
        axum::http::StatusCode::NOT_FOUND,
    );
    std::fs::remove_file(&archive).unwrap();
    repo.finish_backup_cleanup(id).await.unwrap();
    assert_eq!(
        axum::body::to_bytes(response.into_body(), bytes.len())
            .await
            .unwrap()
            .as_ref(),
        bytes
    );
}

async fn exercise_backups(repo: &Repository, session: &crate::session::Session) {
    let grains = repo.db.collection::<Document>("grains");
    let backups = repo.db.collection::<Document>("rustShellBackups");
    let users = repo.db.collection::<Document>("users");
    grains.insert_many([
        doc! {"_id":"backup-owned","userId":"alice","appId":"backup-app","appVersion":4294967295_i64,"title":"Backup title","identityId":"owner-identity",
            "oldUsers":[{"identityId":"historic-identity","credentialIds":["historic-credential"],"profile":{"displayName":{"defaultText":"Historic","localizations":[{"locale":"fr","text":"Historique"}]},"preferredHandle":"historic","pronouns":"female"}}]},
        doc! {"_id":"backup-other","userId":"bob"},
    ]).await.unwrap();
    repo.db.collection::<Document>("apiTokens").insert_one(doc! {"_id":"backup-recipient","grainId":"backup-owned","owner":{"user":{"accountId":"alice","identityId":"current-identity"}},"revoked":true}).await.unwrap();
    for id in ["backup-other", "missing-grain"] {
        assert!(matches!(
            repo.prepare_backup(&session.token, id).await,
            Err(Error::BackupOwnerRequired)
        ));
    }
    assert!(matches!(
        repo.prepare_backup(&session.token, "../invalid").await,
        Err(Error::Invalid(_))
    ));
    let plan = repo
        .prepare_backup(&session.token, "backup-owned")
        .await
        .unwrap();
    assert_eq!(plan.id.len(), 64);
    assert_eq!(plan.owner_id, "alice");
    assert_eq!(plan.info.app_id, "backup-app");
    assert_eq!(plan.info.app_version, u32::MAX);
    assert_eq!(plan.info.owner_identity_id, "owner-identity");
    assert_eq!(plan.info.users.len(), 2);
    assert_eq!(
        plan.info.users[0].translations,
        vec![("fr".into(), "Historique".into())]
    );
    assert_eq!(plan.info.users[0].credentials, vec!["historic-credential"]);
    assert_eq!(plan.info.users[1].identity_id, "current-identity");
    assert_eq!(plan.info.users[1].credentials, vec!["delete-credential"]);
    let mut message = capnp::message::Builder::new_default();
    crate::backend::write_backup_info(&plan.info, message.init_root()).unwrap();
    let wire = message
        .get_root_as_reader::<crate::sandstorm_capnp::grain_capnp::grain_info::Reader>()
        .unwrap();
    assert_eq!(wire.get_app_version(), u32::MAX);
    assert_eq!(
        wire.get_owner_identity_id().unwrap().to_str().unwrap(),
        "owner-identity"
    );
    let historic = wire.get_users().unwrap().get(0);
    assert_eq!(
        historic
            .get_credential_ids()
            .unwrap()
            .get(0)
            .unwrap()
            .to_str()
            .unwrap(),
        "historic-credential"
    );
    assert_eq!(
        historic.get_profile().unwrap().get_pronouns().unwrap(),
        crate::sandstorm_capnp::identity_capnp::profile::Pronouns::Female
    );
    assert_eq!(
        historic
            .get_profile()
            .unwrap()
            .get_display_name()
            .unwrap()
            .get_localizations()
            .unwrap()
            .get(0)
            .get_text()
            .unwrap()
            .to_str()
            .unwrap(),
        "Historique"
    );
    assert!(repo
        .find("fileTokens", doc! {"_id":&plan.id})
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        repo.backup_download(&session.token, &plan.id, false).await,
        Err(Error::BackupUnavailable)
    ));
    repo.ready_backup(&session.token, &plan).await.unwrap();
    repo.finish_backup_cleanup(&plan.id).await.unwrap(); // Must not erase a ready token.
    assert_eq!(
        repo.backup_download(&session.token, &plan.id, false)
            .await
            .unwrap(),
        "Backup title"
    );
    backups
        .update_one(doc! {"_id":&plan.id}, doc! {"$set":{"accountId":"bob"}})
        .await
        .unwrap();
    assert!(matches!(
        repo.backup_download(&session.token, &plan.id, true).await,
        Err(Error::BackupUnavailable)
    ));
    backups
        .update_one(doc! {"_id":&plan.id}, doc! {"$set":{"accountId":"alice"}})
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        repo.backup_download(&session.token, &plan.id, true),
        repo.backup_download(&session.token, &plan.id, true)
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    assert!(matches!(
        repo.backup_download(&session.token, &plan.id, false).await,
        Err(Error::BackupUnavailable)
    ));
    assert!(repo.backup_cleanup().await.unwrap().0.contains(&plan.id));
    repo.finish_backup_cleanup(&plan.id).await.unwrap();
    assert!(backups
        .find_one(doc! {"_id":&plan.id})
        .await
        .unwrap()
        .is_none());
    let revoked = repo
        .prepare_backup(&session.token, "backup-owned")
        .await
        .unwrap();
    let original = users.find_one(doc! {"_id":"alice"}).await.unwrap().unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.ready_backup(&session.token, &revoked).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        repo.backup_download(&session.token, &revoked.id, false)
            .await,
        Err(Error::Unauthorized)
    ));
    users.update_one(doc! {"_id":"alice"},doc! {"$set":{"services.resume.loginTokens":super::presentation::at(&original,"services.resume.loginTokens").unwrap().clone()}}).await.unwrap();
    repo.abandon_backup(&revoked.id).await.unwrap();
    assert!(repo.backup_cleanup().await.unwrap().0.contains(&revoked.id));
    let expired = repo
        .prepare_backup(&session.token, "backup-owned")
        .await
        .unwrap();
    backups
        .update_one(
            doc! {"_id":&expired.id},
            doc! {"$set":{"expires":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.ready_backup(&session.token, &expired).await,
        Err(Error::BackupUnavailable)
    ));
    assert!(repo.backup_cleanup().await.unwrap().0.contains(&expired.id));
    let transferred = repo
        .prepare_backup(&session.token, "backup-owned")
        .await
        .unwrap();
    grains
        .update_one(doc! {"_id":"backup-owned"}, doc! {"$set":{"userId":"bob"}})
        .await
        .unwrap();
    assert!(matches!(
        repo.ready_backup(&session.token, &transferred).await,
        Err(Error::BackupOwnerRequired)
    ));
    repo.abandon_backup(&transferred.id).await.unwrap();
    exercise_restores(repo, session, &plan.info).await;
}

async fn exercise_restores(
    repo: &Repository,
    session: &crate::session::Session,
    info: &BackupInfo,
) {
    repo.db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"type":"account","signupKey":"test-invite","isAdmin":true}},
        )
        .await
        .unwrap();
    let backups = repo.db.collection::<Document>("rustShellBackups");
    let id = repo.prepare_restore(&session.token).await.unwrap();
    assert!(repo.claim_restore(&session.token, &id).await.is_err());
    assert!(repo
        .backup_download(&session.token, &id, false)
        .await
        .is_err());
    backups
        .update_one(doc! {"_id":&id}, doc! {"$set":{"accountId":"bob"}})
        .await
        .unwrap();
    assert!(repo
        .advance_restore(
            &session.token,
            &id,
            crate::repository::BackupState::AwaitingUpload,
            crate::repository::BackupState::Receiving
        )
        .await
        .is_err());
    backups
        .update_one(doc! {"_id":&id}, doc! {"$set":{"accountId":"alice"}})
        .await
        .unwrap();
    repo.advance_restore(
        &session.token,
        &id,
        crate::repository::BackupState::AwaitingUpload,
        crate::repository::BackupState::Receiving,
    )
    .await
    .unwrap();
    assert!(repo
        .advance_restore(
            &session.token,
            &id,
            crate::repository::BackupState::AwaitingUpload,
            crate::repository::BackupState::Receiving
        )
        .await
        .is_err());
    repo.advance_restore(
        &session.token,
        &id,
        crate::repository::BackupState::Receiving,
        crate::repository::BackupState::Uploaded,
    )
    .await
    .unwrap();
    let plan = repo.claim_restore(&session.token, &id).await.unwrap();
    assert!(repo.claim_restore(&session.token, &id).await.is_err());
    assert!(matches!(
        repo.publish_restore(&session.token, &plan, info, None)
            .await,
        Err(Error::Invalid(_))
    ));
    // Cancellation from an old UI may race the already claimed extraction.
    repo.cancel_restore_upload(&session.token, &id)
        .await
        .unwrap();
    let actions = repo.db.collection::<Document>("userActions");
    actions.insert_one(doc! {"_id":"restore-action","userId":"alice","appId":&info.app_id,"packageId":"restore-package","appVersion":0}).await.unwrap();
    assert!(matches!(
        repo.publish_restore(&session.token, &plan, info, None)
            .await,
        Err(Error::Invalid(_))
    ));
    actions
        .update_one(
            doc! {"_id":"restore-action"},
            doc! {"$set":{"appVersion":i64::from(u32::MAX)}},
        )
        .await
        .unwrap();
    // A known abort after extraction can retry the Mongo publication in place.
    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},
        "data":{"failCommands":["findAndModify"],"errorCode":112,"errorLabels":["TransientTransactionError"]}
    }).await.unwrap();
    repo.publish_restore(&session.token, &plan, info, None)
        .await
        .unwrap();
    let grain = repo
        .find("grains", doc! {"_id":&plan.grain_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grain.get_str("identityId").unwrap(), info.owner_identity_id);
    assert_eq!(grain.get_str("packageId").unwrap(), "restore-package");
    assert_eq!(grain.get_array("oldUsers").unwrap().len(), info.users.len());
    assert!(repo
        .publish_restore(&session.token, &plan, info, None)
        .await
        .is_err());
    repo.abandon_restore_claim(&plan).await.unwrap();
    assert!(repo.restore_cleanup_target(&id).await.unwrap().is_none());
    let abandoned = repo.prepare_restore(&session.token).await.unwrap();
    repo.advance_restore(
        &session.token,
        &abandoned,
        crate::repository::BackupState::AwaitingUpload,
        crate::repository::BackupState::Receiving,
    )
    .await
    .unwrap();
    repo.advance_restore(
        &session.token,
        &abandoned,
        crate::repository::BackupState::Receiving,
        crate::repository::BackupState::Uploaded,
    )
    .await
    .unwrap();
    let plan = repo
        .claim_restore(&session.token, &abandoned)
        .await
        .unwrap();
    backups
        .update_one(
            doc! {"_id":&abandoned},
            doc! {"$set":{"expires":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(repo
        .publish_restore(&session.token, &plan, info, None)
        .await
        .is_err());
    assert!(repo.backup_cleanup().await.unwrap().0.contains(&abandoned));
    assert_eq!(
        repo.restore_cleanup_target(&abandoned)
            .await
            .unwrap()
            .unwrap()
            .grain_id,
        plan.grain_id
    );
    let jobs = crate::file_jobs::FileJobs::default();
    let guard = jobs.lock(&abandoned).await;
    assert!(jobs.try_lock(&abandoned).is_none());
    assert!(jobs.try_lock("independent-job").is_some());
    drop(guard);
    assert!(jobs.try_lock(&abandoned).is_some());
}

async fn exercise_restore_policy(repo: &Repository) {
    let users = repo.db.collection::<Document>("users");
    let settings = repo.db.collection::<Document>("settings");
    let grains = repo.db.collection::<Document>("grains");
    let token = "c".repeat(64);
    let now = DateTime::now();
    users.insert_one(doc! {"_id":"policy","type":"account","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"policy-login","when":now}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&token),"accountId":"policy","loginHash":"policy-login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    repo.db
        .collection::<Document>("plans")
        .insert_one(doc! {"_id":"free","grains":2,"storage":100})
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreInvitationRequired
    );
    users
        .update_one(doc! {"_id":"policy"}, doc! {"$set":{"isAdmin":true}})
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreInvitationRequired
    );
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"signupKey":"invite","isAdmin":false}},
        )
        .await
        .unwrap();
    assert!(!repo.restore_needs_ldap_refresh(&token).await.unwrap());
    repo.prepare_restore(&token).await.unwrap();
    grains
        .insert_many([
            doc! {"_id":"policy-live","userId":"policy"},
            doc! {"_id":"policy-trash","userId":"policy","trashed":now},
        ])
        .await
        .unwrap();
    let id = repo.prepare_restore(&token).await.unwrap();
    repo.advance_restore(
        &token,
        &id,
        crate::repository::BackupState::AwaitingUpload,
        crate::repository::BackupState::Receiving,
    )
    .await
    .unwrap();
    repo.advance_restore(
        &token,
        &id,
        crate::repository::BackupState::Receiving,
        crate::repository::BackupState::Uploaded,
    )
    .await
    .unwrap();
    // Uploading does not reserve a grain. Both uploads can finish.
    let second = repo.prepare_restore(&token).await.unwrap();
    repo.advance_restore(
        &token,
        &second,
        crate::repository::BackupState::AwaitingUpload,
        crate::repository::BackupState::Receiving,
    )
    .await
    .unwrap();
    repo.advance_restore(
        &token,
        &second,
        crate::repository::BackupState::Receiving,
        crate::repository::BackupState::Uploaded,
    )
    .await
    .unwrap();
    let plan = repo.claim_restore(&token, &id).await.unwrap();
    grains
        .insert_one(doc! {"_id":"policy-live-2","userId":"policy"})
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreQuotaExceeded
    );
    let info = BackupInfo {
        app_id: "policy-app".into(),
        app_version: 1,
        title: "Restored".into(),
        owner_identity_id: "owner".into(),
        users: vec![],
    };
    repo.db.collection::<Document>("userActions").insert_one(doc! {"_id":"policy-action","userId":"policy","appId":"policy-app","appVersion":1,"packageId":"policy-package"}).await.unwrap();
    assert_eq!(
        repo.publish_restore(&token, &plan, &info, None)
            .await
            .unwrap_err(),
        Error::RestoreQuotaExceeded
    );
    users
        .update_one(doc! {"_id":"policy"}, doc! {"$unset":{"signupKey":""}})
        .await
        .unwrap();
    assert_eq!(
        repo.publish_restore(&token, &plan, &info, None)
            .await
            .unwrap_err(),
        Error::RestoreInvitationRequired
    );
    users
        .update_one(doc! {"_id":"policy"}, doc! {"$set":{"signupKey":"invite"}})
        .await
        .unwrap();
    assert!(grains
        .find_one(doc! {"_id":&plan.grain_id})
        .await
        .unwrap()
        .is_none());
    grains
        .delete_one(doc! {"_id":"policy-live-2"})
        .await
        .unwrap();
    users
        .update_one(doc! {"_id":"policy"}, doc! {"$set":{"storageUsage":100}})
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreQuotaExceeded
    );
    users
        .update_one(doc! {"_id":"policy"}, doc! {"$set":{"isAdmin":true}})
        .await
        .unwrap();
    repo.prepare_restore(&token).await.unwrap();
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"isAdmin":"false","storageUsage":99}},
        )
        .await
        .unwrap();
    // The first extraction owns the final slot until publication or abandonment.
    assert!(matches!(
        repo.claim_restore(&token, &second).await,
        Err(Error::RestoreQuotaExceeded)
    ));
    let mounts = repo.db.collection::<Document>("devpackages");
    mounts
        .insert_one(
            doc! {"_id":"dev-policy-package","appId":"policy-app","manifest":{"appVersion":2}},
        )
        .await
        .unwrap();
    repo.publish_restore(&token, &plan, &info, None)
        .await
        .unwrap();
    mounts
        .delete_one(doc! {"_id":"dev-policy-package"})
        .await
        .unwrap();
    let restored = grains
        .find_one(doc! {"_id":&plan.grain_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.get_str("packageId").unwrap(), "dev-policy-package");
    assert_eq!(restored.get_i64("appVersion").unwrap(), 2);
    assert!(matches!(
        repo.claim_restore(&token, &second).await,
        Err(Error::RestoreQuotaExceeded)
    ));
    settings
        .insert_one(doc! {"_id":"quotaLdapEnabled","value":true})
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"cachedStorageQuota":100}},
        )
        .await
        .unwrap();
    assert!(!repo.restore_needs_ldap_refresh(&token).await.unwrap());
    repo.prepare_restore(&token).await.unwrap(); // LDAP has no grain-count limit.
    settings
        .insert_one(doc! {"_id":"quotaLdapAttribute","value":"storageQuota"})
        .await
        .unwrap();
    assert!(repo.restore_needs_ldap_refresh(&token).await.unwrap());
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"cachedStorageQuota":99}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreQuotaExceeded
    );
    settings
        .delete_many(doc! {"_id":{"$in":["quotaLdapEnabled","quotaLdapAttribute"]}})
        .await
        .unwrap();
    // A login credential can grant organization membership; non-login credentials cannot.
    users
        .insert_one(
            doc! {"_id":"policy-email","services":{"email":{"email":"member@example.test"}}},
        )
        .await
        .unwrap();
    settings.insert_one(doc! {"_id":"organizationMembership","value":{"emailToken":{"enabled":true,"domain":"example.test"}}}).await.unwrap();
    users.update_one(doc! {"_id":"policy"},doc! {"$unset":{"signupKey":""},"$set":{"isAdmin":true,"nonloginCredentials":[{"id":"policy-email"}]}}).await.unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreInvitationRequired
    );
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"loginCredentials":[{"id":"policy-email"}]}},
        )
        .await
        .unwrap();
    repo.prepare_restore(&token).await.unwrap();
    settings
        .delete_one(doc! {"_id":"organizationMembership"})
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreInvitationRequired
    );
    users.update_one(doc! {"_id":"policy"},doc! {"$set":{"isAdmin":false,"expires":DateTime::from_millis(now.timestamp_millis()+3600000),"storageUsage":199999999}}).await.unwrap();
    repo.prepare_restore(&token).await.unwrap(); // Demo does not need an invitation.
    users
        .update_one(
            doc! {"_id":"policy"},
            doc! {"$set":{"storageUsage":200000000}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.prepare_restore(&token).await.unwrap_err(),
        Error::RestoreQuotaExceeded
    );
}

async fn exercise_transactions(repo: &Repository, session: &crate::session::Session) {
    let probes = repo.db.collection::<Document>("transactionProbes");
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (tx, _) = write.parts();
    probes
        .insert_one(doc! {"_id":"rejected"})
        .session(tx)
        .await
        .unwrap();
    assert_eq!(
        write.finish::<()>(Err(Error::Forbidden)).await,
        Err(Error::Forbidden)
    );
    assert!(probes
        .find_one(doc! {"_id":"rejected"})
        .await
        .unwrap()
        .is_none());
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (tx, _) = write.parts();
    probes
        .insert_one(doc! {"_id":"cancelled"})
        .session(tx)
        .await
        .unwrap();
    drop(write);
    assert!(probes
        .find_one(doc! {"_id":"cancelled"})
        .await
        .unwrap()
        .is_none());
    // Driver drop schedules abort asynchronously. Wait for that abort to release
    // the authority lock, without retrying any application mutation.
    let mut write = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match repo.begin_write(&session.token).await {
                Ok(write) => break write,
                Err(Error::Storage(failure))
                    if failure.kind == super::error::StorageFailureKind::TransactionAborted =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("unexpected authorization failure: {error:?}"),
            }
        }
    })
    .await
    .unwrap();
    let (tx, _) = write.parts();
    probes
        .insert_one(doc! {"_id":"committed"})
        .session(tx)
        .await
        .unwrap();
    write.finish(Ok(())).await.unwrap();
    assert!(probes
        .find_one(doc! {"_id":"committed"})
        .await
        .unwrap()
        .is_some());
    let admin = repo.db.client().database("admin");
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (tx, _) = write.parts();
    probes
        .insert_one(doc! {"_id":"commit-retry"})
        .session(tx)
        .await
        .unwrap();
    admin.run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{"failCommands":["commitTransaction"],"errorCode":1,"errorLabels":["UnknownTransactionCommitResult"]}}).await.unwrap();
    write.finish(Ok(())).await.unwrap();
    assert!(probes
        .find_one(doc! {"_id":"commit-retry"})
        .await
        .unwrap()
        .is_some());
    let mut write = repo.begin_write(&session.token).await.unwrap();
    let (tx, _) = write.parts();
    probes
        .insert_one(doc! {"_id":"commit-unknown"})
        .session(tx)
        .await
        .unwrap();
    admin.run_command(doc! {"configureFailPoint":"failCommand","mode":"alwaysOn","data":{"failCommands":["commitTransaction"],"errorCode":1,"errorLabels":["UnknownTransactionCommitResult"]}}).await.unwrap();
    let outcome = write.finish(Ok(())).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    let Error::Storage(failure) = outcome.unwrap_err() else {
        panic!("expected preserved storage failure")
    };
    assert_eq!(
        failure.kind,
        super::error::StorageFailureKind::CommitUnknown
    );
    assert!(std::error::Error::source(&failure).is_some());

    let indexes = repo
        .db
        .collection::<Document>("rustShellBackups")
        .list_indexes()
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    for name in ["rust_backup_expiry", "rust_backup_state_expiry"] {
        let index = indexes
            .iter()
            .find(|index| index.options.as_ref().and_then(|o| o.name.as_deref()) == Some(name))
            .unwrap();
        assert!(index.options.as_ref().unwrap().expire_after.is_none());
    }
}

async fn exercise_invalidation(repo: &Repository) {
    let settings = repo.db.collection::<Document>("settings");
    let mut tls = repo.tls_changes.subscribe();
    settings
        .insert_one(doc! {"_id":"tlsKeys","value":{"key":"key1","certChain":"cert1"}})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tls.changed())
        .await
        .unwrap()
        .unwrap();
    let mut shell = repo.changes.subscribe();
    shell.borrow_and_update();
    repo.db
        .collection::<Document>("sessions")
        .insert_one(doc! {"_id":"unrelated-probe"})
        .await
        .unwrap();
    settings
        .update_one(doc! {"_id":"tlsKeys"}, doc! {"$set":{"value.key":"key2"}})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tls.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !shell.has_changed().unwrap(),
        "session and settings writes must not wake shell projections"
    );
    settings
        .insert_one(doc! {"_id":"unrelated-tls-setting","value":1})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("notifications")
        .insert_one(doc! {"_id":"invalidation-probe"})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), shell.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !tls.has_changed().unwrap(),
        "unrelated settings and notifications must not wake TLS lookups"
    );
    settings.delete_one(doc! {"_id":"tlsKeys"}).await.unwrap();
}

async fn exercise_rename(repo: &Repository, session: &crate::session::Session) {
    let grains = repo.db.collection::<Document>("grains");
    let tokens = repo.db.collection::<Document>("apiTokens");
    grains
        .insert_many([
            doc! {"_id":"rename-owned","userId":"alice","title":"Original"},
            doc! {"_id":"rename-shared","userId":"bob","title":"Upstream"},
        ])
        .await
        .unwrap();
    tokens.insert_many([
        doc! {"_id":"rename-owner-token","grainId":"rename-owned","owner":{"user":{"accountId":"bob","title":"Personal","renamed":true}}},
        doc! {"_id":"rename-shared-a","grainId":"rename-shared","created":DateTime::from_millis(1),"owner":{"user":{"accountId":"alice","title":"Upstream"}}},
        doc! {"_id":"rename-shared-b","grainId":"rename-shared","created":DateTime::from_millis(2),"owner":{"user":{"accountId":"alice","title":"Other"}}},
        doc! {"_id":"rename-foreign","grainId":"rename-shared","owner":{"user":{"accountId":"carol","title":"Carol"}}},
    ]).await.unwrap();
    let renamed = repo
        .rename_grain(&session.token, "rename-owned", "  Owner renamed  ")
        .await
        .unwrap();
    assert_eq!(renamed.title, "Owner renamed");
    assert_eq!(renamed.owner_title, "Owner renamed");
    let token = tokens
        .find_one(doc! {"_id":"rename-owner-token"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        presentation::string(&token, "owner.user.upstreamTitle"),
        "Owner renamed"
    );
    assert_eq!(presentation::string(&token, "owner.user.title"), "Personal");
    let renamed = repo
        .rename_grain(&session.token, "rename-shared", "My name")
        .await
        .unwrap();
    assert_eq!(renamed.title, "My name");
    assert_eq!(renamed.owner_title, "Upstream");
    for id in ["rename-shared-a", "rename-shared-b"] {
        let token = tokens.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert_eq!(presentation::string(&token, "owner.user.title"), "My name");
        assert_eq!(
            presentation::string(&token, "owner.user.upstreamTitle"),
            "Upstream"
        );
    }
    let renamed = repo
        .rename_grain(&session.token, "rename-shared", "Upstream")
        .await
        .unwrap();
    assert_eq!(renamed.title, "Upstream");
    for id in ["rename-shared-a", "rename-shared-b"] {
        let token = tokens.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(presentation::at(&token, "owner.user.renamed").is_none());
        assert!(presentation::at(&token, "owner.user.upstreamTitle").is_none());
    }
    let foreign = tokens
        .find_one(doc! {"_id":"rename-foreign"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(presentation::string(&foreign, "owner.user.title"), "Carol");
    assert_eq!(
        repo.rename_grain(&session.token, "private", "Hacked")
            .await
            .unwrap_err(),
        Error::GrainUnavailable
    );
    assert!(matches!(
        repo.rename_grain(&session.token, "rename-owned", "   ")
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        repo.rename_grain(&"0".repeat(64), "rename-owned", "Hacked")
            .await
            .unwrap_err(),
        Error::Unauthorized
    );
    tokens
        .delete_many(doc! {"grainId":{"$in":["rename-owned","rename-shared"]}})
        .await
        .unwrap();
    grains
        .delete_many(doc! {"_id":{"$in":["rename-owned","rename-shared"]}})
        .await
        .unwrap();
}

async fn exercise_installations(repo: &Repository) {
    let token = "e".repeat(64);
    let id = "a".repeat(32);
    let update_id = "b".repeat(32);
    let now = DateTime::now();
    let users = repo.db.collection::<Document>("users");
    let packages = repo.db.collection::<Document>("packages");
    users.insert_one(doc! {"_id":"install-reader","type":"account","signupKey":"invite","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"install-login","when":now}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&token),"accountId":"install-reader","loginHash":"install-login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    packages.insert_one(doc! {"_id":&id,"appId":"install-test","status":"ready","progress":1,"manifest":{"appVersion":2,"appTitle":{"defaultText":"Native package"},"appMarketingVersion":{"defaultText":"2.0"},"metadata":{"shortDescription":{"defaultText":"Description"}}}}).await.unwrap();
    repo.db.collection::<Document>("userActions").insert_many([
        doc! {"_id":"install-mine","userId":"install-reader","appId":"install-test","packageId":&id,"appVersion":2},
        doc! {"_id":"install-foreign","userId":"alice","appId":"install-test","appVersion":99},
    ]).await.unwrap();
    repo.db.collection::<Document>("grains").insert_many([
        doc! {"_id":"install-old","userId":"install-reader","appId":"install-test","packageId":"old","appVersion":1},
        doc! {"_id":"install-newer","userId":"install-reader","appId":"install-test","packageId":"newer","appVersion":3},
        doc! {"_id":"install-other","userId":"alice","appId":"install-test","packageId":"old","appVersion":1},
    ]).await.unwrap();
    repo.db.collection::<Document>("appIndex").insert_one(doc! {"_id":"install-test","packageId":&update_id,"name":"Update","version":"3.0","versionNumber":3}).await.unwrap();
    let catalog = repo.install_catalog(&token).await.unwrap();
    assert!(catalog.permissions.can_install && catalog.permissions.can_upload);
    assert_eq!(catalog.market_url, "https://apps.sandstorm.org/");
    assert_eq!(catalog.updates.len(), 1);
    assert_eq!(
        catalog.updates[0].url,
        format!("https://apps.sandstorm.org/packages/{update_id}")
    );
    let mut installation = repo.installation_watch(&token, &id).unwrap();
    let first = installation.next(repo, None).await.unwrap();
    assert_eq!(first.title, "Native package");
    assert_eq!(first.description, "Description");
    assert!(first.installed && !first.newer_installed);
    assert_eq!(first.older_grains, 1);
    assert_eq!(
        repo.installation_state(&token, &"f".repeat(32))
            .await
            .unwrap()
            .status,
        "missing"
    );
    assert!(matches!(
        repo.installation_state(&token, "INVALID").await,
        Err(Error::Invalid(_))
    ));
    let mut pending = Box::pin(installation.next(repo, Some(&first)));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    packages
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"status":"download","progress":0.25}},
        )
        .await
        .unwrap();
    let changed = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.status, "download");
    assert_eq!(changed.progress, 0.25);
    users
        .update_one(
            doc! {"_id":"install-reader"},
            doc! {"$unset":{"signupKey":""}},
        )
        .await
        .unwrap();
    let denied = installation.next(repo, Some(&changed)).await.unwrap();
    assert!(!denied.permissions.can_install && !denied.permissions.can_upload);
    users
        .update_one(
            doc! {"_id":"install-reader"},
            doc! {"$set":{"expires":DateTime::from_millis(now.timestamp_millis()+3600000)}},
        )
        .await
        .unwrap();
    let demo = repo.installation_state(&token, &id).await.unwrap();
    assert!(demo.permissions.can_install && !demo.permissions.can_upload);
    users.update_one(doc! {"_id":"install-reader"},doc! {"$unset":{"expires":""},"$set":{"loginCredentials":[{"id":"install-credential"}]}}).await.unwrap();
    users
        .insert_one(doc! {"_id":"install-credential","services":{"ldap":{}}})
        .await
        .unwrap();
    let settings = repo.db.collection::<Document>("settings");
    settings
        .insert_one(doc! {"_id":"organizationMembership","value":{"ldap":{"enabled":true}}})
        .await
        .unwrap();
    let member = repo.installation_state(&token, &id).await.unwrap();
    assert!(member.permissions.can_install && member.permissions.can_upload);
    settings
        .delete_one(doc! {"_id":"organizationMembership"})
        .await
        .unwrap();
    settings
        .insert_one(doc! {"_id":"appMarketUrl","value":"https://user:password@example.test/"})
        .await
        .unwrap();
    assert!(matches!(
        repo.install_catalog(&token).await,
        Err(Error::Invalid(_))
    ));
    settings
        .delete_one(doc! {"_id":"appMarketUrl"})
        .await
        .unwrap();
    let current = repo.installation_state(&token, &id).await.unwrap();
    let mut installation = repo.installation_watch(&token, &id).unwrap();
    assert_eq!(installation.next(repo, None).await.unwrap(), current);
    let pending = installation.next(repo, Some(&current));
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    users
        .update_one(
            doc! {"_id":"install-reader"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap_err(),
        Error::Unauthorized
    );
    repo.db
        .collection::<Document>("userActions")
        .delete_many(doc! {"appId":"install-test"})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .delete_many(doc! {"appId":"install-test"})
        .await
        .unwrap();
}

async fn exercise_confirmation(repo: &Repository) {
    let token = "f".repeat(64);
    let id = "1".repeat(32);
    let old = "2".repeat(32);
    let now = DateTime::now();
    let users = repo.db.collection::<Document>("users");
    let packages = repo.db.collection::<Document>("packages");
    let actions = repo.db.collection::<Document>("userActions");
    users.insert_one(doc! {"_id":"confirmation","type":"account","signupKey":"invite","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"confirmation-login","when":now}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&token),"accountId":"confirmation","loginHash":"confirmation-login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    packages.insert_many([
        doc! {"_id":&old,"appId":"confirm-test","status":"ready","manifest":{"appVersion":1,"actions":[]}},
        doc! {"_id":&id,"appId":"confirm-test","status":"ready","shouldCleanup":true,"manifest":{"appVersion":2,"appTitle":{"defaultText":"Installed"},"appMarketingVersion":{"defaultText":"2.0"},"actions":[
            {"input":{"none":null},"title":{"defaultText":"Create"},"nounPhrase":{"defaultText":"document"},"command":{"argv":["/test","--new"],"environ":[{"key":"MODE","value":"safe"}]}},
            {"input":{"capability":{}},"title":{"defaultText":"Import"},"command":{"argv":["/test","--import"]}}
        ]}},
    ]).await.unwrap();
    actions.insert_many([
        doc! {"_id":"confirmation-old","userId":"confirmation","packageId":&old,"appId":"confirm-test","appVersion":1},
        doc! {"_id":"confirmation-foreign","userId":"alice","packageId":&old,"appId":"confirm-test","appVersion":99},
    ]).await.unwrap();
    let mine = doc! {"userId":"confirmation","appId":"confirm-test"};
    let notices = repo.db.collection::<Document>("notifications");
    let other = doc! {"other-app":{"packageId":"another-release"}};
    let mut updates = other.clone();
    updates.insert("confirm-test", doc! {"packageId":&id});
    notices
        .insert_one(doc! {"_id":"combined-update","userId":"confirmation","appUpdates":updates})
        .await
        .unwrap();
    repo.confirm_installation(&token, &id).await.unwrap();
    let notice = notices
        .find_one(doc! {"_id":"combined-update"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notice.get_document("appUpdates").unwrap(), &other);
    notices
        .delete_one(doc! {"_id":"combined-update"})
        .await
        .unwrap();
    assert_eq!(actions.count_documents(mine.clone()).await.unwrap(), 1);
    let action = actions.find_one(mine.clone()).await.unwrap().unwrap();
    assert_eq!(action.get_str("packageId").unwrap(), id);
    assert_eq!(presentation::string(&action, "title.defaultText"), "Create");
    assert_eq!(
        presentation::string(&action, "nounPhrase.defaultText"),
        "document"
    );
    assert_eq!(
        action
            .get_document("command")
            .unwrap()
            .get_array("argv")
            .unwrap(),
        &vec![Bson::String("/test".into()), Bson::String("--new".into())]
    );
    assert_eq!(
        actions
            .find_one(doc! {"_id":"confirmation-foreign"})
            .await
            .unwrap()
            .unwrap()
            .get_i32("appVersion")
            .unwrap(),
        99
    );
    assert!(packages
        .find_one(doc! {"_id":&old})
        .await
        .unwrap()
        .unwrap()
        .get_bool("shouldCleanup")
        .unwrap());
    let target = packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    assert!(!target.contains_key("shouldCleanup"));
    assert_eq!(
        target
            .get_i64("rustShellInstallRevision")
            .or_else(|_| target.get_i32("rustShellInstallRevision").map(i64::from))
            .unwrap(),
        1
    );
    // The legacy worker's pre-install snapshot cannot claim deletion afterwards.
    assert_eq!(
        packages
            .update_one(
                doc! {"_id":&id,"status":"ready","rustShellInstallRevision":{"$exists":false}},
                doc! {"$set":{"status":"delete"}}
            )
            .await
            .unwrap()
            .modified_count,
        0
    );
    repo.confirm_installation(&token, &id).await.unwrap();
    assert_eq!(actions.count_documents(mine.clone()).await.unwrap(), 1);
    assert!(matches!(
        repo.confirm_installation(&token, &old).await,
        Err(Error::Invalid(_))
    ));
    let before = actions.find_one(mine.clone()).await.unwrap().unwrap();
    let before_package = packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    let admin = repo.db.client().database("admin");
    admin.run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{"failCommands":["insert"],"errorCode":121}}).await.unwrap();
    assert!(matches!(
        repo.confirm_installation(&token, &id).await,
        Err(Error::Storage(_))
    ));
    assert_eq!(
        actions.find_one(mine.clone()).await.unwrap().unwrap(),
        before
    );
    assert_eq!(
        packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap(),
        before_package
    );
    users
        .update_one(
            doc! {"_id":"confirmation"},
            doc! {"$unset":{"signupKey":""}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.confirm_installation(&token, &id).await.unwrap_err(),
        Error::InstallInvitationRequired
    );
    users
        .update_one(
            doc! {"_id":"confirmation"},
            doc! {"$set":{"signupKey":"invite"}},
        )
        .await
        .unwrap();
    for status in ["download", "failed", "delete"] {
        packages
            .update_one(doc! {"_id":&id}, doc! {"$set":{"status":status}})
            .await
            .unwrap();
        assert!(matches!(
            repo.confirm_installation(&token, &id).await,
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            actions.find_one(mine.clone()).await.unwrap().unwrap(),
            before
        );
    }
    users
        .update_one(
            doc! {"_id":"confirmation"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.confirm_installation(&token, &id).await.unwrap_err(),
        Error::Unauthorized
    );
    actions
        .delete_many(doc! {"appId":"confirm-test"})
        .await
        .unwrap();
    packages
        .delete_many(doc! {"appId":"confirm-test"})
        .await
        .unwrap();
}

async fn exercise_upgrades(repo: &Repository) {
    let token = "9".repeat(64);
    let id = "7".repeat(32);
    let now = DateTime::now();
    let users = repo.db.collection::<Document>("users");
    let packages = repo.db.collection::<Document>("packages");
    let actions = repo.db.collection::<Document>("userActions");
    let grains = repo.db.collection::<Document>("grains");
    let sessions = repo.db.collection::<Document>("sessions");
    users.insert_one(doc! {"_id":"upgrade-test","type":"account","signupKey":"invite","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"upgrade-login","when":now}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&token),"accountId":"upgrade-test","loginHash":"upgrade-login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    packages.insert_one(doc! {"_id":&id,"appId":"upgrade-app","status":"ready","shouldCleanup":true,"manifest":{"appVersion":2}}).await.unwrap();
    assert!(matches!(
        repo.upgrade_installation(&token, &id).await,
        Err(Error::Invalid(_))
    ));
    actions.insert_one(doc! {"_id":"upgrade-action","userId":"upgrade-test","appId":"upgrade-app","packageId":&id,"appVersion":2}).await.unwrap();
    for (name, owner, version, package) in [
        ("upgrade-old", "upgrade-test", 1, "old"),
        ("upgrade-equal", "upgrade-test", 2, "old"),
        ("upgrade-newer", "upgrade-test", 3, "newer"),
        ("upgrade-foreign", "alice", 1, "old"),
        ("upgrade-current", "upgrade-test", 2, id.as_str()),
    ] {
        grains.insert_one(doc! {"_id":name,"userId":owner,"appId":"upgrade-app","appVersion":version,"packageId":package,"packageSalt":"before","trashed":now}).await.unwrap();
        sessions
            .insert_one(doc! {"_id":name,"grainId":name})
            .await
            .unwrap();
    }
    // Force failure after metadata writes; neither metadata nor sessions may leak.
    repo.db.client().database("admin").run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{"failCommands":["delete"],"errorCode":121}}).await.unwrap();
    assert!(repo.upgrade_installation(&token, &id).await.is_err());
    assert_eq!(
        grains
            .find_one(doc! {"_id":"upgrade-old"})
            .await
            .unwrap()
            .unwrap()
            .get_str("packageId")
            .unwrap(),
        "old"
    );
    assert_eq!(
        sessions
            .count_documents(doc! {"_id":{"$regex":"^upgrade-"}})
            .await
            .unwrap(),
        5
    );
    assert_eq!(repo.upgrade_installation(&token, &id).await.unwrap(), 2);
    for name in ["upgrade-equal", "upgrade-old"] {
        let grain = grains.find_one(doc! {"_id":name}).await.unwrap().unwrap();
        assert_eq!(grain.get_str("packageId").unwrap(), id);
        assert_eq!(grain.get_i32("appVersion").unwrap(), 2);
        assert_ne!(grain.get_str("packageSalt").unwrap(), "before");
        assert!(sessions
            .find_one(doc! {"grainId":name})
            .await
            .unwrap()
            .is_none());
    }
    for name in ["upgrade-newer", "upgrade-foreign", "upgrade-current"] {
        assert_eq!(
            grains
                .find_one(doc! {"_id":name})
                .await
                .unwrap()
                .unwrap()
                .get_str("packageSalt")
                .unwrap(),
            "before"
        );
        assert!(sessions
            .find_one(doc! {"grainId":name})
            .await
            .unwrap()
            .is_some());
    }
    assert!(!packages
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap()
        .contains_key("shouldCleanup"));
    assert_eq!(repo.upgrade_installation(&token, &id).await.unwrap(), 0);
    actions
        .update_one(
            doc! {"_id":"upgrade-action"},
            doc! {"$set":{"appVersion":3}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.upgrade_installation(&token, &id).await,
        Err(Error::Invalid(_))
    ));
    actions
        .update_one(
            doc! {"_id":"upgrade-action"},
            doc! {"$set":{"appVersion":2}},
        )
        .await
        .unwrap();
    packages
        .update_one(doc! {"_id":&id}, doc! {"$set":{"status":"delete"}})
        .await
        .unwrap();
    assert!(matches!(
        repo.upgrade_installation(&token, &id).await,
        Err(Error::Invalid(_))
    ));
    users
        .update_one(
            doc! {"_id":"upgrade-test"},
            doc! {"$unset":{"signupKey":""}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.upgrade_installation(&token, &id).await,
        Err(Error::InstallInvitationRequired)
    ));
    users
        .update_one(
            doc! {"_id":"upgrade-test"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.upgrade_installation(&token, &id).await,
        Err(Error::Unauthorized)
    ));
    grains
        .delete_many(doc! {"appId":"upgrade-app"})
        .await
        .unwrap();
    sessions
        .delete_many(doc! {"_id":{"$regex":"^upgrade-"}})
        .await
        .unwrap();
    actions
        .delete_many(doc! {"appId":"upgrade-app"})
        .await
        .unwrap();
    packages.delete_one(doc! {"_id":&id}).await.unwrap();
}

async fn exercise_package_installer(repo: &Repository) {
    let token = "8".repeat(64);
    let id = "d".repeat(32);
    let now = DateTime::now();
    let users = repo.db.collection::<Document>("users");
    let packages = repo.db.collection::<Document>("packages");
    users.insert_one(doc! {"_id":"package-installer","type":"account","signupKey":"invite","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"package-login","when":now}]}}}).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {"_id":hash(&token),"accountId":"package-installer","loginHash":"package-login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    repo.check_package_upload(&token).await.unwrap();
    assert!(repo
        .request_package(&token, &id, "file:///tmp/package.spk", false)
        .await
        .is_err());
    repo.request_package(&token, &id, "https://example.test/package.spk", false)
        .await
        .unwrap();
    let old = repo
        .package_jobs()
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.id == id)
        .unwrap();
    repo.request_package(&token, &id, "https://other.test/package.spk", true)
        .await
        .unwrap();
    assert_eq!(
        repo.package_jobs()
            .await
            .unwrap()
            .into_iter()
            .find(|job| job.id == id)
            .unwrap()
            .generation,
        old.generation
    );
    repo.package_progress(&old, "failed", 0.0, Some("test"))
        .await
        .unwrap();
    repo.request_package(&token, &id, "", true).await.unwrap();
    let job = repo
        .package_jobs()
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.id == id)
        .unwrap();
    assert_ne!(job.generation, old.generation);
    repo.package_progress(&old, "failed", 0.0, Some("stale"))
        .await
        .unwrap();
    assert_eq!(
        packages
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .unwrap()
            .get_str("status")
            .unwrap(),
        "download"
    );
    let mut message = capnp::message::Builder::new_default();
    {
        let mut manifest =
            message.init_root::<crate::sandstorm_capnp::package_capnp::manifest::Builder>();
        manifest.set_app_version(42);
        manifest
            .reborrow()
            .init_app_title()
            .set_default_text("Native package");
        manifest
            .reborrow()
            .init_continue_command()
            .init_argv(1)
            .set(0, "/start");
        let mut action = manifest.reborrow().init_actions(1).get(0);
        action.reborrow().init_input().set_none(());
        action.reborrow().init_command().init_argv(1).set(0, "/new");
        action.init_title().set_default_text("Create");
        let mut metadata = manifest.init_metadata();
        metadata
            .reborrow()
            .init_icons()
            .init_app_grid()
            .set_svg("<svg xmlns='http://www.w3.org/2000/svg' id='native-package-test'/>");
        metadata
            .init_description()
            .set_default_text("Native long description");
    }
    let info = crate::domain::VerifiedPackage {
        id: id.clone(),
        app_id: "native-package-test".into(),
        manifest: capnp::serialize::write_message_to_words(&message),
        fingerprint: "A".repeat(40),
    };
    assert!(repo.publish_package(&old, &info).await.is_err());
    let assets = repo.db.collection::<Document>("staticAssets");
    let before = assets.count_documents(doc! {}).await.unwrap();
    repo.db.client().database("admin").run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{"failCommands":["update"],"errorCode":121}}).await.unwrap();
    assert!(repo.publish_package(&job, &info).await.is_err());
    assert_eq!(assets.count_documents(doc! {}).await.unwrap(), before);
    repo.publish_package(&job, &info).await.unwrap();
    let package = packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    assert_eq!(package.get_str("status").unwrap(), "ready");
    assert_eq!(
        presentation::string(&package, "manifest.appTitle.defaultText"),
        "Native package"
    );
    let icon = presentation::string(&package, "manifest.metadata.icons.appGrid.assetId");
    assert!(repo
        .image_asset(&icon, super::ImageKind::Icon)
        .await
        .unwrap()
        .is_some());
    repo.confirm_installation(&token, &id).await.unwrap();
    let action = repo
        .db
        .collection::<Document>("userActions")
        .find_one(doc! {"packageId":&id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        action
            .get_document("command")
            .unwrap()
            .get_array("argv")
            .unwrap(),
        &vec![Bson::String("/new".into())]
    );
    assert!(repo.publish_package(&job, &info).await.is_err());
    // A delayed failure cannot overwrite a committed ready package.
    repo.package_progress(&job, "failed", 0.0, Some("late"))
        .await
        .unwrap();
    assert_eq!(
        packages
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .unwrap()
            .get_str("status")
            .unwrap(),
        "ready"
    );
    users
        .update_one(
            doc! {"_id":"package-installer"},
            doc! {"$set":{"expires":now.timestamp_millis()+3600000}},
        )
        .await
        .unwrap();
    assert!(repo.check_package_upload(&token).await.is_err());
    assert!(repo
        .request_package(
            &token,
            &"c".repeat(32),
            "https://example.test/custom.spk",
            false
        )
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":"package-installer"},
            doc! {"$set":{"services.resume.loginTokens":[]}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.request_package(&token, &id, "", false).await,
        Err(Error::Unauthorized)
    ));
    repo.db
        .collection::<Document>("userActions")
        .delete_many(doc! {"packageId":&id})
        .await
        .unwrap();
    packages.delete_one(doc! {"_id":&id}).await.unwrap();
}

async fn exercise_app_maintenance(repo: &Repository) {
    let settings = repo.db.collection::<Document>("settings");
    let original_settings = repo
        .aggregate(
            "settings",
            vec![doc! {"$match":{"_id":{"$in":["appUpdatesEnabled","appIndexUrl"]}}}],
        )
        .await
        .unwrap();
    let base = "https://index.example.test";
    for (id, value) in [
        ("appUpdatesEnabled", Bson::Boolean(true)),
        ("appIndexUrl", Bson::String(base.into())),
    ] {
        settings
            .update_one(doc! {"_id":id}, doc! {"$set":{"value":value}})
            .upsert(true)
            .await
            .unwrap();
    }
    let packages = repo.db.collection::<Document>("packages");
    let notifications = repo.db.collection::<Document>("notifications");
    let actions = repo.db.collection::<Document>("userActions");
    let index = repo.db.collection::<Document>("appIndex");
    let id = "b".repeat(32);
    let app:AppIndexEntry=serde_json::from_value(serde_json::json!({"appId":"maintenance-app","packageId":id,"versionNumber":2,"name":"Maintenance","version":"2.0"})).unwrap();
    repo.db
        .collection::<Document>("users")
        .insert_one(doc! {"_id":"maintenance-user","type":"account"})
        .await
        .unwrap();
    actions.insert_many([
        doc! {"_id":"maintenance-a","userId":"maintenance-user","appId":&app.app_id,"appVersion":1},
        doc! {"_id":"maintenance-b","userId":"maintenance-user","appId":&app.app_id,"appVersion":0},
        doc! {"_id":"maintenance-current","userId":"alice","appId":&app.app_id,"appVersion":2},
    ]).await.unwrap();
    repo.apply_app_index_entry(base, &app).await.unwrap();
    let queued = packages.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    assert!(queued.get_bool("isAutoUpdated").unwrap());
    assert_eq!(
        queued.get_str("url").unwrap(),
        format!("{base}/packages/{id}")
    );
    assert_eq!(
        queued.get_str("rustShellExpectedAppId").unwrap(),
        app.app_id
    );
    packages.update_one(doc! {"_id":&id},doc! {"$set":{"status":"ready","appId":&app.app_id,"manifest":{"appVersion":2},"shouldCleanup":true}}).await.unwrap();
    assert!(
        repo.claim_package_delete(&id).await.unwrap().is_none(),
        "pending notifications retain the new package"
    );
    repo.db.client().database("admin").run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},"data":{"failCommands":["insert"],"errorCode":121}}).await.unwrap();
    assert!(repo.notify_app_update(&id).await.is_err());
    assert!(!packages
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap()
        .contains_key("rustShellUpdateNotified"));
    repo.notify_app_update(&id).await.unwrap();
    let notice = notifications
        .find_one(doc! {"userId":"maintenance-user","appUpdates":{"$exists":true}})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        presentation::string(&notice, "appUpdates.maintenance-app.packageId"),
        id
    );
    assert_eq!(
        notifications
            .count_documents(doc! {"userId":"maintenance-user"})
            .await
            .unwrap(),
        1
    );
    assert!(notifications
        .find_one(doc! {"userId":"alice","appUpdates.maintenance-app":{"$exists":true}})
        .await
        .unwrap()
        .is_none());
    assert!(repo.claim_package_delete(&id).await.unwrap().is_none());
    notifications
        .update_one(
            doc! {"_id":notice.get_str("_id").unwrap()},
            doc! {"$set":{"isUnread":false}},
        )
        .await
        .unwrap();
    repo.notify_app_update(&id).await.unwrap();
    repo.apply_app_index_entry(base, &app).await.unwrap();
    assert!(!notifications
        .find_one(doc! {"_id":notice.get_str("_id").unwrap()})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    // A migrated legacy notification must not become unread again either.
    packages
        .update_one(
            doc! {"_id":&id},
            doc! {"$unset":{"rustShellUpdateNotified":""}},
        )
        .await
        .unwrap();
    repo.notify_app_update(&id).await.unwrap();
    assert!(!notifications
        .find_one(doc! {"_id":notice.get_str("_id").unwrap()})
        .await
        .unwrap()
        .unwrap()
        .get_bool("isUnread")
        .unwrap());
    notifications
        .delete_many(doc! {"userId":"maintenance-user"})
        .await
        .unwrap();
    // Every reference class independently prevents deletion.
    for (collection, row) in [
        ("grains", doc! {"_id":"maintenance-ref","packageId":&id}),
        (
            "userActions",
            doc! {"_id":"maintenance-ref","packageId":&id},
        ),
        (
            "settings",
            doc! {"_id":"preinstalledApps","value":[{"appId":&app.app_id,"packageId":&id}]},
        ),
    ] {
        repo.db
            .collection::<Document>(collection)
            .insert_one(row.clone())
            .await
            .unwrap();
        packages
            .update_one(doc! {"_id":&id}, doc! {"$set":{"shouldCleanup":true}})
            .await
            .unwrap();
        assert!(repo.claim_package_delete(&id).await.unwrap().is_none());
        repo.db
            .collection::<Document>(collection)
            .delete_one(doc! {"_id":row.get_str("_id").unwrap()})
            .await
            .unwrap();
    }
    let assets = repo.db.collection::<Document>("staticAssets");
    assets
        .insert_many([
            doc! {"_id":"maintenance-icon","refcount":1},
            doc! {"_id":"maintenance-double","refcount":2},
        ])
        .await
        .unwrap();
    packages.update_one(doc! {"_id":&id},doc! {"$set":{"shouldCleanup":true,"manifest.metadata.icons.appGrid":{"assetId":"maintenance-icon","assetId2xDpi":"maintenance-double"}}}).await.unwrap();
    let deletion = repo.claim_package_delete(&id).await.unwrap().unwrap();
    assert_eq!(
        repo.claim_package_delete(&id)
            .await
            .unwrap()
            .unwrap()
            .generation,
        deletion.generation
    );
    repo.finish_package_delete(&deletion).await.unwrap();
    repo.finish_package_delete(&deletion).await.unwrap();
    assert!(packages.find_one(doc! {"_id":&id}).await.unwrap().is_none());
    assert!(assets
        .find_one(doc! {"_id":"maintenance-icon"})
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        assets
            .find_one(doc! {"_id":"maintenance-double"})
            .await
            .unwrap()
            .unwrap()
            .get_i32("refcount")
            .unwrap(),
        1
    );
    // A source change during a request cannot publish data from the old index.
    settings
        .update_one(
            doc! {"_id":"appUpdatesEnabled"},
            doc! {"$set":{"value":false}},
        )
        .await
        .unwrap();
    assert!(repo.apply_app_index_entry(base, &app).await.is_err());
    let fingerprint = "B".repeat(40);
    let job = MaintenanceJob {
        id: format!("keybase:{fingerprint}"),
        revision: 1,
        url: "unused".into(),
    };
    let queue = repo.db.collection::<Document>("rustShellMaintenance");
    queue
        .insert_one(doc! {"_id":&job.id,"revision":1,"nextRun":DateTime::from_millis(0)})
        .await
        .unwrap();
    let response = serde_json::json!({"status":{"code":0},"them":[{"basics":{"username":"author"},"profile":{"full_name":"Author"},"proofs_summary":{"all":[{"service":"github","status":"verified","bad.key":"drop","$bad":"drop","nested":{"url":"drop"}}]}}]});
    repo.publish_keybase(&job, &response).await.unwrap();
    let profiles = repo.db.collection::<Document>("keybaseProfiles");
    let profile = profiles
        .find_one(doc! {"_id":&fingerprint})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(profile.get_str("handle").unwrap(), "author");
    let proof = profile.get_array("proofs").unwrap()[0]
        .as_document()
        .unwrap();
    assert_eq!(proof.get_str("status").unwrap(), "unverified");
    assert_eq!(proof.len(), 2);
    assert!(!queue
        .find_one(doc! {"_id":&job.id})
        .await
        .unwrap()
        .unwrap()
        .contains_key("nextRun"));
    queue
        .update_one(
            doc! {"_id":&job.id},
            doc! {"$inc":{"revision":1},"$set":{"nextRun":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    repo.publish_keybase(&job, &serde_json::json!({"them":[]}))
        .await
        .unwrap();
    assert_eq!(
        profiles
            .find_one(doc! {"_id":&fingerprint})
            .await
            .unwrap()
            .unwrap(),
        profile,
        "stale response cannot replace a newer request"
    );
    let job = MaintenanceJob { revision: 2, ..job };
    assert!(repo
        .publish_keybase(&job, &serde_json::json!({"status":{"code":1},"them":[]}))
        .await
        .is_err());
    repo.publish_keybase(&job, &serde_json::json!({"them":[]}))
        .await
        .unwrap();
    assert_eq!(
        profiles
            .find_one(doc! {"_id":&fingerprint})
            .await
            .unwrap()
            .unwrap()
            .len(),
        1
    );

    // Exercise the same HTTP fetch/JSON pipeline as the Keybase worker using a
    // local fixture, without contacting Keybase or changing production URLs.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/lookup", listener.local_addr().unwrap());
        let body = response.to_string();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        });
        queue
            .update_one(
                doc! {"_id":&job.id},
                doc! {"$set":{"revision":3,"nextRun":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        let job = MaintenanceJob {
            revision: 3,
            url,
            ..job
        };
        crate::package_install::maintenance::refresh(repo, &job)
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(
            profiles
                .find_one(doc! {"_id":&fingerprint})
                .await
                .unwrap()
                .unwrap()
                .get_str("handle")
                .unwrap(),
            "author"
        );
    }
    actions
        .delete_many(doc! {"appId":&app.app_id})
        .await
        .unwrap();
    index.delete_one(doc! {"_id":&app.app_id}).await.unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":["appUpdatesEnabled","appIndexUrl"]}})
        .await
        .unwrap();
    if !original_settings.is_empty() {
        settings.insert_many(original_settings).await.unwrap();
    }
    repo.db
        .collection::<Document>("users")
        .delete_one(doc! {"_id":"maintenance-user"})
        .await
        .unwrap();
}

async fn exercise_account_suspension(repo: &Repository, admin: &str) {
    use crate::shell_capnp::AccountStateChange::{Activate, ScheduleDeletion, Suspend};
    let users = repo.db.collection::<Document>("users");
    let grains = repo.db.collection::<Document>("grains");
    let grants = repo.db.collection::<Document>("apiTokens");
    let sessions = repo.db.collection::<Document>("rustShellLinkedSessions");
    let ui = repo.db.collection::<Document>("sessions");
    let actor = "suspension-subject";
    let token = hash(actor);
    let now = DateTime::now();
    users.insert_many([
        doc!{"_id":actor,"type":"account","loginCredentials":[{"id":"s-login"}],"nonloginCredentials":[{"id":"s-private"},{"id":"s-shared"}],
            "services":{"resume":{"loginTokens":[{"hashedToken":actor,"when":now}]}}},
        doc!{"_id":"s-other","type":"account","loginCredentials":[{"id":"s-shared"}]},
        doc!{"_id":"s-login","type":"credential","services":{"resume":{"loginTokens":[]}}},
        doc!{"_id":"s-private","type":"credential"},doc!{"_id":"s-shared","type":"credential"}
    ]).await.unwrap();
    grains
        .insert_one(doc! {"_id":"s-grain","userId":actor})
        .await
        .unwrap();
    grants
        .insert_one(doc! {"_id":"s-grant","owner":{"user":{"accountId":actor}}})
        .await
        .unwrap();
    sessions.insert_one(doc!{"_id":hash(&token),"accountId":actor,"loginHash":actor,"expires":now.timestamp_millis()+3600000}).await.unwrap();
    ui.insert_one(doc! {"_id":"s-ui","userId":actor,"grainId":"s-grain"})
        .await
        .unwrap();
    assert!(repo
        .change_user_state(&token, "s-other", Activate, Suspend)
        .await
        .is_err());
    assert!(repo
        .change_user_state(admin, "invite-admin", Activate, Suspend)
        .await
        .is_err());
    assert!(
        repo.change_user_state(admin, actor, Activate, Suspend)
            .await
            .unwrap()
            .0
            .suspended
    );
    assert_eq!(
        users
            .count_documents(
                doc! {"_id":{"$in":["s-login","s-private"]},"suspended.accountId":actor}
            )
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        users
            .count_documents(doc! {"_id":"s-shared","suspended":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    assert!(repo.authorize(&token).await.is_err());
    assert!(ui.find_one(doc! {"_id":"s-ui"}).await.unwrap().is_none());
    assert_eq!(
        grains
            .count_documents(doc! {"_id":"s-grain","suspended":true})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        grants
            .count_documents(doc! {"_id":"s-grant","suspended":true})
            .await
            .unwrap(),
        1
    );
    assert!(
        repo.change_user_state(admin, actor, Suspend, ScheduleDeletion)
            .await
            .unwrap()
            .0
            .deletion_pending
    );
    assert!(repo
        .change_user_state(admin, actor, Suspend, Activate)
        .await
        .is_err());
    assert!(
        !repo
            .change_user_state(admin, actor, ScheduleDeletion, Activate)
            .await
            .unwrap()
            .0
            .suspended
    );
    assert_eq!(
        users
            .count_documents(
                doc! {"_id":{"$in":["s-login","s-private",actor]},"suspended":{"$exists":true}}
            )
            .await
            .unwrap(),
        0
    );
    assert!(repo.authorize(&token).await.is_err());
    assert!(grains
        .find_one(doc! {"_id":"s-grain","suspended":{"$exists":false}})
        .await
        .unwrap()
        .is_some());
    assert!(grants
        .find_one(doc! {"_id":"s-grant","suspended":{"$exists":false}})
        .await
        .unwrap()
        .is_some());
}

async fn exercise_invitations(repo: &Repository) {
    let users = repo.db.collection::<Document>("users");
    let invitations = repo.db.collection::<Document>("signupKeys");
    let sessions = repo.db.collection::<Document>("rustShellLinkedSessions");
    let now = DateTime::now();
    for name in ["invite-admin", "invite-first", "invite-second"] {
        users
            .insert_one(
                doc! {"_id":name, "type":"account", "isAdmin":name == "invite-admin",
                "loginCredentials":[{"id":format!("{name}-credential")}],
                "services":{"resume":{"loginTokens":[{"hashedToken":name,"when":now}]}}},
            )
            .await
            .unwrap();
        sessions.insert_one(doc!{"_id":hash(name),"accountId":name,"loginHash":name,"expires":now.timestamp_millis()+3_600_000}).await.unwrap();
    }
    assert_eq!(
        repo.create_invitation("invite-first").await.unwrap_err(),
        Error::AdminRequired
    );
    assert!(matches!(
        repo.prepare_email_invitation("invite-first", "fixture@example.test")
            .await,
        Err(Error::AdminRequired)
    ));
    use crate::shell_capnp::DirectAccess::{Administrator, Member, None as NoGrant};
    // Read authority normally uses a 64-character session cookie.
    let admin_cookie = hash("directory administrator");
    sessions.insert_one(doc!{"_id":hash(&admin_cookie),"accountId":"invite-admin","loginHash":"invite-admin","expires":now.timestamp_millis()+3_600_000}).await.unwrap();
    users.insert_many((0..51).map(|i|doc!{"_id":format!("directory-{i:02}"),"profile":{"name":"Directory pagination fixture"},"type":"account"})).await.unwrap();
    let first_page = repo
        .user_directory(
            &admin_cookie,
            "Directory pagination fixture",
            "",
            Default::default(),
        )
        .await
        .unwrap();
    let (first, next) = (first_page.users, first_page.next);
    assert_eq!(first.len(), 50);
    assert_eq!(next, first.last().unwrap().id);
    let last_page = repo
        .user_directory(
            &admin_cookie,
            "Directory pagination fixture",
            &next,
            Default::default(),
        )
        .await
        .unwrap();
    let (last, next) = (last_page.users, last_page.next);
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].id, "directory-50");
    assert!(next.is_empty());
    users
        .delete_many(doc! {"profile.name":"Directory pagination fixture"})
        .await
        .unwrap();
    assert!(
        repo.read_user(&admin_cookie, "invite-admin")
            .await
            .unwrap()
            .own
    );
    assert!(repo
        .user_directory(&admin_cookie, ".*", "", Default::default())
        .await
        .unwrap()
        .users
        .is_empty());
    assert!(repo
        .set_user_access(&admin_cookie, "invite-admin", Administrator, NoGrant)
        .await
        .is_err());
    assert!(matches!(
        repo.set_user_access("invite-first", "invite-second", NoGrant, Administrator)
            .await,
        Err(Error::AdminRequired)
    ));
    assert!(repo
        .set_user_access(&admin_cookie, "invite-second", Member, Administrator)
        .await
        .is_err());
    let target = repo
        .set_user_access(&admin_cookie, "invite-second", NoGrant, Member)
        .await
        .unwrap();
    assert_eq!(target.access, Member);
    assert_eq!(
        repo.set_user_access(&admin_cookie, "invite-second", Member, NoGrant)
            .await
            .unwrap()
            .access,
        NoGrant
    );
    Box::pin(exercise_account_suspension(repo, &admin_cookie)).await;
    let (mail_key, _) = repo
        .prepare_email_invitation("invite-admin", "fixture@example.test")
        .await
        .unwrap();
    let row = invitations
        .find_one(doc! {"_id":&mail_key})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("email").unwrap(), "fixture@example.test");
    assert!(!row.get_bool("definitelySent").unwrap());
    repo.mark_invitation_sent(&mail_key).await.unwrap();
    assert!(invitations
        .find_one(doc! {"_id":mail_key, "definitelySent":true})
        .await
        .unwrap()
        .is_some());
    let key = repo.create_invitation("invite-admin").await.unwrap();
    let key = key.as_str();
    invitations
        .update_one(
            doc! {"_id":key},
            doc! {"$set":{"quota":0,"note":"team","email":"invite@example.test"}},
        )
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        repo.accept_invitation("invite-first", key),
        repo.accept_invitation("invite-second", key)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    assert!(matches!(
        first.as_ref().err().or(second.as_ref().err()),
        Some(Error::Invalid(_))
    ));
    let (winner, other) = if first.is_ok() {
        ("invite-first", "invite-second")
    } else {
        ("invite-second", "invite-first")
    };
    let user = users.find_one(doc! {"_id":winner}).await.unwrap().unwrap();
    assert_eq!(user.get_str("signupKey").unwrap(), key);
    assert_eq!(user.get_str("signupEmail").unwrap(), "invite@example.test");
    assert_eq!(user.get_str("signupNote").unwrap(), "team");
    assert_eq!(user.get_i32("quota").unwrap(), 0);
    assert!(repo.accept_invitation(other, key).await.is_err());
    let fresh = repo.create_invitation("invite-admin").await.unwrap();
    let fresh = fresh.as_str();
    repo.accept_invitation(winner, fresh).await.unwrap();
    users
        .update_one(
            doc! {"_id":other},
            doc! {"$set":{"expires":DateTime::from_millis(now.timestamp_millis()+60_000)}},
        )
        .await
        .unwrap();
    assert!(repo.accept_invitation(other, fresh).await.is_err());
    assert!(!invitations
        .find_one(doc! {"_id":fresh})
        .await
        .unwrap()
        .unwrap()
        .get_bool("used")
        .unwrap());
}

async fn exercise_account_settings(repo: &Repository, session: &crate::session::Session) {
    let users = repo.db.collection::<Document>("users");
    users.insert_many([
        doc!{"_id":"account-email","services":{"email":{"email":"verified@example.test"}},"unverifiedEmail":"unverified@example.test"},
        doc!{"_id":"account-github","services":{"github":{"username":"octocat","emails":[{"email":"github@example.test","verified":true},{"email":"unverified@example.test","verified":false}]}}},
        doc!{"_id":"account-google","services":{"google":{"email":"google@example.test","verified_email":false}}},
        doc!{"_id":"account-foreign","services":{"email":{"email":"foreign@example.test"}}},
        doc!{"_id":"account-ldap","services":{"ldap":{"username":"directory-user","rawAttrs":{"mail":"directory@example.test"}}}},
    ]).await.unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{
                "loginCredentials":[{"id":"account-email"},{"id":"account-github"}],
                "nonloginCredentials":[{"id":"account-google"},{"id":"account-ldap"}],
                "primaryEmail":"missing@example.test"
            }},
        )
        .await
        .unwrap();
    use crate::domain::CredentialChange::{SetLoginAllowed, Unlink};
    for change in [Unlink, SetLoginAllowed(false), SetLoginAllowed(true)] {
        assert_eq!(
            repo.change_credential(&session.token, "account-foreign", change)
                .await
                .unwrap_err(),
            Error::CredentialNotOwned
        );
        assert!(repo
            .change_credential("wrong-session", "account-email", change)
            .await
            .is_err());
    }
    // Other accounts' non-login links prevent promotion, too.
    users.insert_one(doc!{"_id":"account-other","type":"account","nonloginCredentials":[{"id":"account-google"}]}).await.unwrap();
    assert!(session
        .change_credential("account-google", SetLoginAllowed(true))
        .await
        .is_err());
    users.update_one(doc!{"_id":"account-other"},doc!{"$set":{"loginCredentials":[{"id":"account-google"}]},"$unset":{"nonloginCredentials":1}}).await.unwrap();
    assert!(session
        .change_credential("account-google", SetLoginAllowed(true))
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$push":{"nonloginCredentials":{"id":"missing-credential"}}},
        )
        .await
        .unwrap();
    assert!(session
        .change_credential("missing-credential", SetLoginAllowed(true))
        .await
        .is_err());
    session
        .change_credential("missing-credential", Unlink)
        .await
        .unwrap();
    users
        .delete_one(doc! {"_id":"account-other"})
        .await
        .unwrap();
    let promoted = session
        .change_credential("account-google", SetLoginAllowed(true))
        .await
        .unwrap();
    assert!(promoted
        .credentials
        .iter()
        .any(|row| row.id == "account-google" && row.login));
    let repeated = session
        .change_credential("account-google", SetLoginAllowed(true))
        .await
        .unwrap();
    assert_eq!(promoted, repeated);
    session
        .change_credential("account-google", SetLoginAllowed(false))
        .await
        .unwrap();
    let detached = session
        .change_credential("account-ldap", Unlink)
        .await
        .unwrap();
    assert!(!detached
        .credentials
        .iter()
        .any(|row| row.id == "account-ldap"));
    assert!(
        users
            .find_one(doc! {"_id":"account-ldap"})
            .await
            .unwrap()
            .is_some(),
        "unlink must not delete the credential"
    );
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$push":{"nonloginCredentials":{"id":"account-ldap"}}},
        )
        .await
        .unwrap();
    // Use independent sessions so it is the account write, not the linked-session
    // lock, that prevents simultaneous removal of both remaining login methods.
    let other_token = "account-race-session";
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{"_id":hash(other_token),"accountId":"alice","loginHash":"login","expires":DateTime::now().timestamp_millis()+3600000}).await.unwrap();
    let (first, second) = tokio::join!(
        repo.change_credential(&session.token, "account-email", Unlink),
        repo.change_credential(other_token, "account-github", SetLoginAllowed(false))
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let after = repo.account_settings(&session.token).await.unwrap();
    let last = &after.credentials.iter().find(|row| row.login).unwrap().id;
    assert!(repo
        .change_credential(&session.token, last, Unlink)
        .await
        .is_err());
    assert!(repo
        .change_credential(&session.token, last, SetLoginAllowed(false))
        .await
        .is_err());
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_one(doc! {"_id":hash(other_token)})
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{
                "loginCredentials":[{"id":"account-email"},{"id":"account-github"}],
                "nonloginCredentials":[{"id":"account-google"},{"id":"account-ldap"}]
            }},
        )
        .await
        .unwrap();
    let state = session.account_settings().await.unwrap();
    assert_eq!(state.credentials.len(), 4);
    assert_eq!(state.credentials[1].name, "octocat");
    assert!(!state.credentials[2].login);
    assert_eq!(state.emails.iter().filter(|row| row.primary).count(), 1);
    assert_eq!(state.emails[0].email, "verified@example.test");
    assert!(!state
        .emails
        .iter()
        .any(|row| row.email == "google@example.test" || row.email == "foreign@example.test"));
    assert!(state
        .emails
        .iter()
        .any(|row| row.email == "directory@example.test" && row.verified));
    for email in [
        "unverified@example.test",
        "foreign@example.test",
        "google@example.test",
        "",
    ] {
        assert!(session.set_primary_email(email).await.is_err());
    }
    let state = session
        .set_primary_email("github@example.test")
        .await
        .unwrap();
    assert!(state
        .emails
        .iter()
        .any(|row| row.email == "github@example.test" && row.primary));
    assert_eq!(
        users
            .find_one(doc! {"_id":"alice"})
            .await
            .unwrap()
            .unwrap()
            .get_str("primaryEmail")
            .unwrap(),
        "github@example.test"
    );
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$pull":{"loginCredentials":{"id":"account-github"}}},
        )
        .await
        .unwrap();
    assert!(session
        .set_primary_email("github@example.test")
        .await
        .is_err());
    assert!(repo.account_settings("wrong-session").await.is_err());
    assert!(repo
        .set_primary_email("wrong-session", "verified@example.test")
        .await
        .is_err());
    users.update_one(doc!{"_id":"alice"},doc!{"$set":{"loginCredentials":[]},"$unset":{"nonloginCredentials":1,"primaryEmail":1}}).await.unwrap();
    users.delete_many(doc!{"_id":{"$in":["account-email","account-github","account-google","account-foreign","account-ldap"]}}).await.unwrap();
}

async fn exercise_credential_linking(repo: &Repository, session: &crate::session::Session) {
    use crate::domain::{CredentialProfile, VerifiedCredential};
    let users = repo.db.collection::<Document>("users");
    let verified = |id: &str, account: &str, allow_login| VerifiedCredential {
        id: id.into(),
        account_id: account.into(),
        allow_login,
        profile: CredentialProfile {
            name: "Verified profile".into(),
            handle: "verified".into(),
            pronoun: "neutral".into(),
            identicon: id.into(),
            picture: None,
        },
    };
    for id in [
        "link-new",
        "link-shared",
        "link-used",
        "link-unused",
        "link-demo-new",
    ] {
        users.insert_one(doc!{"_id":id,"type":"credential","profile":{"name":"Credential"},"services":{"email":{"email":format!("{id}@test")}}}).await.unwrap();
    }
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-new", "wrong-account", true))
        .await
        .is_err());
    let state = repo
        .link_verified_credential(&session.token, &verified("link-new", "alice", true))
        .await
        .unwrap();
    assert!(state
        .credentials
        .iter()
        .any(|row| row.id == "link-new" && row.login));
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-new", "alice", true))
        .await
        .is_err());
    users
        .insert_one(
            doc! {"_id":"link-other","type":"account","nonloginCredentials":[{"id":"link-shared"}]},
        )
        .await
        .unwrap();
    let shared = repo
        .link_verified_credential(&session.token, &verified("link-shared", "alice", true))
        .await
        .unwrap();
    assert!(shared
        .credentials
        .iter()
        .any(|row| row.id == "link-shared" && !row.login));
    for (account, credential) in [
        ("link-used-account", "link-used"),
        ("link-unused-account", "link-unused"),
    ] {
        users.insert_one(doc!{"_id":account,"type":"account","loginCredentials":[{"id":credential}],"nonloginCredentials":[]}).await.unwrap();
    }
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {"_id":"link-owned-grain","userId":"link-used-account"})
        .await
        .unwrap();
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-used", "alice", true))
        .await
        .is_err());
    assert!(users
        .find_one(doc! {"_id":"link-used-account"})
        .await
        .unwrap()
        .is_some());
    users
        .update_one(
            doc! {"_id":"link-unused-account"},
            doc! {"$set":{"plan":"paid"}},
        )
        .await
        .unwrap();
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-unused", "alice", false))
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":"link-unused-account"},
            doc! {"$unset":{"plan":1},"$set":{"payments.id":"billing-customer"}},
        )
        .await
        .unwrap();
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-unused", "alice", false))
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":"link-unused-account"},
            doc! {"$unset":{"payments":1}},
        )
        .await
        .unwrap();
    repo.link_verified_credential(&session.token, &verified("link-unused", "alice", false))
        .await
        .unwrap();
    assert!(users
        .find_one(doc! {"_id":"link-unused-account"})
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .account_settings(&session.token)
        .await
        .unwrap()
        .credentials
        .iter()
        .any(|row| row.id == "link-unused" && !row.login));
    // Multiple owners must not make an in-use credential eligible.
    users.insert_many([
        doc!{"_id":"link-empty-conflict","type":"account","loginCredentials":[{"id":"link-used"}],"nonloginCredentials":[]},
    ]).await.unwrap();
    assert!(repo
        .link_verified_credential(&session.token, &verified("link-used", "alice", true))
        .await
        .is_err());
    assert!(users
        .find_one(doc! {"_id":"link-empty-conflict"})
        .await
        .unwrap()
        .is_some());
    users
        .delete_one(doc! {"_id":"link-empty-conflict"})
        .await
        .unwrap();
    let token = hash("native-demo-link-test");
    let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 3600000);
    users.insert_many([
        doc!{"_id":"link-demo","type":"account","expires":expires,"loginCredentials":[{"id":"link-demo-credential"}],"nonloginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"demo-link","when":DateTime::now()}]}}},
        doc!{"_id":"link-demo-credential","type":"credential","expires":expires,"profile":{},"services":{"demo":{}}},
    ]).await.unwrap();
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&token),"accountId":"link-demo","loginHash":"demo-link","expires":expires.timestamp_millis()}).await.unwrap();
    assert!(repo
        .link_verified_credential(&token, &verified("link-demo-new", "link-demo", true))
        .await
        .is_err());
    let permitted = Repository {
        resume_quota_locks: Default::default(),
        storage_epoch: repo.storage_epoch,
        saml_signer_cache: Default::default(),
        db: repo.db.clone(),
        main_url: repo.main_url.clone(),
        billing_enabled: repo.billing_enabled,
        allow_uninvited: true,
        static_prefix: repo.static_prefix.clone(),
        wildcard: repo.wildcard.clone(),
        observation_owner: repo.observation_owner.clone(),
        account_notices: repo.account_notices.clone(),
        session_readiness: repo.session_readiness.clone(),
        upload_changes: repo.upload_changes.clone(),
        network_watches: repo.network_watches.clone(),
        grain_session_changes: repo.grain_session_changes.clone(),
        grain_list_changes: repo.grain_list_changes.clone(),
        notification_list_changes: repo.notification_list_changes.clone(),
        changes: repo.changes.clone(),
        configuration_dirty: repo.configuration_dirty.clone(),
        configuration: repo.configuration.clone(),
        tls_changes: repo.tls_changes.clone(),
        installation_changes: repo.installation_changes.clone(),
        installation_events: repo.installation_events.clone(),
        file_changes: repo.file_changes.clone(),
    };
    assert!(permitted
        .link_verified_credential(&token, &verified("link-shared", "link-demo", true))
        .await
        .is_err());
    let upgraded = permitted
        .link_verified_credential(&token, &verified("link-demo-new", "link-demo", true))
        .await
        .unwrap();
    assert!(upgraded
        .credentials
        .iter()
        .any(|row| row.id == "link-demo-new" && row.login));
    assert!(upgraded
        .credentials
        .iter()
        .any(|row| row.id == "link-demo-credential" && !row.login));
    let demo = users
        .find_one(doc! {"_id":"link-demo"})
        .await
        .unwrap()
        .unwrap();
    assert!(!demo.contains_key("expires"));
    assert_eq!(
        demo.get_document("profile")
            .unwrap()
            .get_str("name")
            .unwrap(),
        "Verified profile"
    );
    assert!(!users
        .find_one(doc! {"_id":"link-demo-credential"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("expires"));
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_one(doc! {"_id":hash(&token)})
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"loginCredentials":[],"nonloginCredentials":[]}},
        )
        .await
        .unwrap();
    repo.db
        .collection::<Document>("grains")
        .delete_one(doc! {"_id":"link-owned-grain"})
        .await
        .unwrap();
    users.delete_many(doc!{"_id":{"$in":["link-new","link-shared","link-used","link-unused","link-demo-new","link-other","link-used-account","link-demo","link-demo-credential"]}}).await.unwrap();
}

async fn exercise_email_credentials(repo: &Repository, session: &crate::session::Session) {
    let users = repo.db.collection::<Document>("users");
    let settings = repo.db.collection::<Document>("settings");
    let saved = settings.find_one(doc! {"_id":"emailToken"}).await.unwrap();
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":true}})
        .upsert(true)
        .await
        .unwrap();
    let now = DateTime::now();
    let email = "native-code@example.test";
    users.insert_one(doc!{"_id":"native-code-credential","type":"credential","profile":{},"services":{"email":{"email":email,"tokens":[
        {"algorithm":"sha-256-scoped-v1","purpose":{"kind":"link","account":"alice","allowLogin":true},"digest":hash("valid-code"),"createdAt":now},
        {"algorithm":"sha-256-scoped-v1","purpose":{"kind":"link","account":"alice","allowLogin":true},"digest":hash("expired-code"),"createdAt":DateTime::from_millis(now.timestamp_millis()-3600000)},
        {"algorithm":"unsupported","digest":hash("wrong-algorithm"),"createdAt":now},
        {"algorithm":"sha-256-scoped-v1","purpose":{"kind":"link","account":"alice","allowLogin":false},"digest":hash("separate-code"),"createdAt":now}
    ]}}}).await.unwrap();
    for code in ["bad-code", "expired-code", "wrong-algorithm", ""] {
        assert_eq!(
            repo.verify_email_credential(&session.token, email, code, true)
                .await
                .unwrap_err(),
            Error::InvalidEmailCode
        );
    }
    assert_eq!(
        repo.verify_email_credential(&session.token, "other@example.test", "valid-code", true)
            .await
            .unwrap_err(),
        Error::InvalidEmailCode
    );
    assert!(repo
        .verify_email_credential("wrong-session", email, "valid-code", true)
        .await
        .is_err());
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":false}})
        .await
        .unwrap();
    assert!(repo
        .verify_email_credential(&session.token, email, "valid-code", true)
        .await
        .is_err());
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":true}})
        .await
        .unwrap();
    // Failed linking must roll back code consumption rather than burn a valid code.
    users.insert_one(doc!{"_id":"native-code-used","type":"account","plan":"paid","loginCredentials":[{"id":"native-code-credential"}],"nonloginCredentials":[]}).await.unwrap();
    assert!(repo
        .verify_email_credential(&session.token, email, "valid-code", true)
        .await
        .is_err());
    assert!(users
        .find_one(
            doc! {"_id":"native-code-credential","services.email.tokens.digest":hash("valid-code")}
        )
        .await
        .unwrap()
        .is_some());
    users
        .delete_one(doc! {"_id":"native-code-used"})
        .await
        .unwrap();
    let second = hash("native-email-race");
    repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc!{"_id":hash(&second),"accountId":"alice","loginHash":"login","expires":now.timestamp_millis()+3600000}).await.unwrap();
    let (first, second_result) = tokio::join!(
        repo.verify_email_credential(&session.token, email, "  valid-code  ", true),
        repo.verify_email_credential(&second, email, "valid-code", true)
    );
    assert_eq!(
        usize::from(first.is_ok()) + usize::from(second_result.is_ok()),
        1
    );
    assert!(repo
        .account_settings(&session.token)
        .await
        .unwrap()
        .credentials
        .iter()
        .any(|row| row.id == "native-code-credential" && row.login));
    assert!(users
        .find_one(
            doc! {"_id":"native-code-credential","services.email.tokens.digest":hash("valid-code")}
        )
        .await
        .unwrap()
        .is_none());
    assert!(users.find_one(doc!{"_id":"native-code-credential","services.email.tokens.digest":hash("separate-code")}).await.unwrap().is_some());
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"loginCredentials":[],"nonloginCredentials":[]}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.verify_email_credential(&session.token, email, "valid-code", true)
            .await
            .unwrap_err(),
        Error::InvalidEmailCode
    );
    let nonlogin = repo
        .verify_email_credential(&session.token, email, "separate-code", false)
        .await
        .unwrap();
    assert!(nonlogin
        .credentials
        .iter()
        .any(|row| row.id == "native-code-credential" && !row.login));
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$set":{"nonloginCredentials":[]}},
        )
        .await
        .unwrap();
    users
        .delete_one(doc! {"_id":"native-code-credential"})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_one(doc! {"_id":hash(&second)})
        .await
        .unwrap();
    settings
        .delete_one(doc! {"_id":"emailToken"})
        .await
        .unwrap();
    if let Some(saved) = saved {
        settings.insert_one(saved).await.unwrap();
    }
}

async fn exercise_login_options(repo: &Repository, session: &crate::session::Session) {
    let settings = repo.db.collection::<Document>("settings");
    let ids = [
        "devAccounts",
        "emailToken",
        "ldap",
        "github",
        "google",
        "oidc",
        "saml",
    ];
    let saved: Vec<Document> = settings
        .find(doc! {"_id":{"$in":ids}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    assert_eq!(
        repo.login_options(false).await.unwrap(),
        crate::read_model::LoginOptions::default()
    );
    assert!(repo.login_options(true).await.unwrap().dev);
    settings
        .insert_many(
            ids.iter()
                .map(|id| doc! {"_id":id,"value":true,"private":"must-not-leak"}),
        )
        .await
        .unwrap();
    let options = repo.login_options(false).await.unwrap();
    assert!(
        options.dev
            && options.email
            && options.ldap
            && options.github
            && options.google
            && options.oidc
            && options.saml
    );
    let encoded = serde_json::to_value(&options).unwrap();
    assert_eq!(encoded.as_object().unwrap().len(), 7);
    assert!(encoded
        .as_object()
        .unwrap()
        .values()
        .all(serde_json::Value::is_boolean));
    let account = session.account_settings().await.unwrap();
    assert!(
        account.email_enabled
            && account.github_enabled
            && account.google_enabled
            && account.oidc_enabled
            && account.saml_enabled
    );
    settings
        .update_one(doc! {"_id":"devAccounts"}, doc! {"$set":{"value":false}})
        .await
        .unwrap();
    settings.delete_one(doc! {"_id":"github"}).await.unwrap();
    let options = repo.login_options(true).await.unwrap();
    assert!(!options.dev && !options.github);
    assert!(!session.account_settings().await.unwrap().github_enabled);
    settings
        .delete_one(doc! {"_id":"devAccounts"})
        .await
        .unwrap();
    assert!(repo.login_options(true).await.unwrap().dev);
    assert!(!repo.login_options(false).await.unwrap().dev);
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    if !saved.is_empty() {
        settings.insert_many(saved).await.unwrap();
    }
}

async fn exercise_email_delivery(repo: &Repository, session: &crate::session::Session) {
    let settings = repo.db.collection::<Document>("settings");
    let users = repo.db.collection::<Document>("users");
    let ids = [
        "emailToken",
        "smtpConfig",
        "serverTitle",
        "organizationSettings",
        "organizationMembership",
    ];
    let saved: Vec<Document> = settings
        .find(doc! {"_id":{"$in":ids}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    settings.insert_many([
        doc!{"_id":"emailToken","value":true},doc!{"_id":"smtpConfig","value":{"hostname":"relay.test","port":"2525","returnAddress":"test@test.example","auth":{"user":"user","pass":"secret"}}},
        doc!{"_id":"serverTitle","value":"Native test"},doc!{"_id":"organizationSettings","value":{"disallowGuests":true}},
        doc!{"_id":"organizationMembership","value":{"emailToken":{"enabled":true,"domain":"example.test"}}},
    ]).await.unwrap();
    assert!(matches!(
        repo.prepare_verification_email(&session.token, "outside@other.test", "code", true)
            .await,
        Err(Error::Invalid("User not in organization."))
    ));
    assert!(users
        .find_one(doc! {"services.email.email":"outside@other.test"})
        .await
        .unwrap()
        .is_none());
    assert!(repo
        .prepare_verification_email("wrong-session", "send@example.test", "code", true)
        .await
        .is_err());
    let issued = repo
        .prepare_verification_email(&session.token, "send@example.test", "first", true)
        .await
        .unwrap();
    assert_eq!(issued.credential_id, hash("email:send@example.test"));
    assert_eq!(
        issued.account_key,
        Some(repo.session(&session.token).await.unwrap().account.key)
    );
    assert_eq!(issued.settings.port, 2525);
    assert_eq!(issued.settings.server_title, "Native test");
    let doc = users
        .find_one(doc! {"_id":&issued.credential_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.get_str("type").unwrap(), "credential");
    assert!(doc.get_document("profile").unwrap().is_empty());
    assert!(!doc.to_string().contains("first"));
    repo.prepare_verification_email(&session.token, "send@example.test", "second", true)
        .await
        .unwrap();
    repo.prepare_verification_email(&session.token, "send@example.test", "third", true)
        .await
        .unwrap();
    assert!(repo
        .prepare_verification_email(&session.token, "send@example.test", "fourth", true)
        .await
        .is_err());
    repo.discard_verification_email(&issued).await.unwrap();
    assert!(users
        .find_one(doc! {"_id":&issued.credential_id,"services.email.tokens.digest":hash("second")})
        .await
        .unwrap()
        .is_some());
    repo.prepare_verification_email(&session.token, "send@example.test", "fourth", true)
        .await
        .unwrap();
    users.update_one(doc!{"_id":&issued.credential_id},doc!{"$set":{"services.email.tokens.0.createdAt":DateTime::from_millis(DateTime::now().timestamp_millis()-3600001)}}).await.unwrap();
    repo.prepare_verification_email(&session.token, "send@example.test", "after-expiry", true)
        .await
        .unwrap();
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":false}})
        .await
        .unwrap();
    assert!(repo
        .prepare_verification_email(&session.token, "disabled@example.test", "code", true)
        .await
        .is_err());
    users
        .delete_one(doc! {"_id":&issued.credential_id})
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    if !saved.is_empty() {
        settings.insert_many(saved).await.unwrap();
    }
}

async fn exercise_email_login(repo: &Repository) {
    let settings = repo.db.collection::<Document>("settings");
    let users = repo.db.collection::<Document>("users");
    let ids = [
        "emailToken",
        "organizationSettings",
        "organizationMembership",
        "preinstalledApps",
        "quotaLdapAttribute",
    ];
    let saved: Vec<Document> = settings
        .find(doc! {"_id":{"$in":ids}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    settings.insert_many([
        doc!{"_id":"emailToken","value":true},
        doc!{"_id":"preinstalledApps","value":[{"appId":"login-app","packageId":"login-package","status":"ready"}]},
    ]).await.unwrap();
    repo.db.collection::<Document>("packages").insert_one(doc!{"_id":"login-package","appId":"login-app","status":"ready","manifest":{"appVersion":1,"actions":[{"input":{"none":null},"title":{"defaultText":"New"},"command":{"argv":["/app"]}}]}}).await.unwrap();
    let email = "new-login@example.test";
    let issued = repo.prepare_login_email(email, "first").await.unwrap();
    assert_eq!(issued.account_key, None);
    assert!(repo.login_with_email(email, "wrong", None).await.is_err());
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .insert_one(doc! {"_id":"expired-email-login-test","expires":0})
        .await
        .unwrap();
    let login = repo.login_with_email(email, " first ", None).await.unwrap();
    let links = repo.db.collection::<Document>("rustShellLinkedSessions");
    let issued_link = links
        .find_one(doc! {"_id":hash(&login.token)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        issued_link
            .get_datetime("expiresAt")
            .unwrap()
            .timestamp_millis(),
        issued_link.get_i64("expires").unwrap()
    );
    // Expiry remains authoritative before asynchronous removal. Sign-in does no global sweep.
    assert!(repo
        .authorize_key("expired-email-login-test")
        .await
        .is_err());
    assert_eq!(
        links
            .delete_one(doc! {"_id":"expired-email-login-test"})
            .await
            .unwrap()
            .deleted_count,
        1
    );
    assert!(!login.refresh_quota);
    let account = repo.authorize(&login.token).await.unwrap();
    assert_eq!(account.name, "new_login");
    assert!(!account.user.contains_key("isAdmin"));
    assert!(!account.user.contains_key("signupKey"));
    assert!(repo
        .db
        .collection::<Document>("userActions")
        .find_one(doc! {"userId":&account.account_id,"packageId":"login-package"})
        .await
        .unwrap()
        .is_some());
    assert!(repo.login_with_email(email, "first", None).await.is_err());
    repo.prepare_login_email(email, "second").await.unwrap();
    let second = repo
        .login_with_email(email, "second", Some(&login.token))
        .await
        .unwrap();
    assert!(repo.session(&login.token).await.is_err());
    assert_eq!(
        repo.authorize(&second.token).await.unwrap().account_id,
        account.account_id
    );
    repo.prepare_login_email(email, "denied").await.unwrap();
    users
        .update_one(
            doc! {"_id":&account.account_id},
            doc! {"$set":{"suspended":{"admin":true}}},
        )
        .await
        .unwrap();
    assert!(repo.login_with_email(email, "denied", None).await.is_err());
    users.update_one(doc!{"_id":&account.account_id},doc!{"$unset":{"suspended":""},"$set":{"loginCredentials":[],"nonloginCredentials":[{"id":&issued.credential_id}]}}).await.unwrap();
    assert!(repo.login_with_email(email, "denied", None).await.is_err());
    users.update_one(doc!{"_id":&account.account_id},doc!{"$set":{"loginCredentials":[{"id":&issued.credential_id}],"nonloginCredentials":[]}}).await.unwrap();
    settings.insert_many([doc!{"_id":"organizationSettings","value":{"disallowGuests":true}},doc!{"_id":"organizationMembership","value":{"emailToken":{"enabled":true,"domain":"elsewhere.test"}}}]).await.unwrap();
    assert!(repo.login_with_email(email, "denied", None).await.is_err());
    settings
        .delete_many(doc! {"_id":{"$in":["organizationSettings","organizationMembership"]}})
        .await
        .unwrap();
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":false}})
        .await
        .unwrap();
    assert!(repo.login_with_email(email, "denied", None).await.is_err());
    settings
        .update_one(doc! {"_id":"emailToken"}, doc! {"$set":{"value":true}})
        .await
        .unwrap();
    // Rejections roll back consumption. Two competing valid logins cannot replay it.
    let (a, b) = tokio::join!(
        repo.login_with_email(email, "denied", None),
        repo.login_with_email(email, "denied", None)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    repo.prepare_login_email(email, "expired").await.unwrap();
    users.update_one(doc!{"_id":&issued.credential_id},doc!{"$set":{"services.email.tokens.0.createdAt":DateTime::from_millis(DateTime::now().timestamp_millis()-3600001)}}).await.unwrap();
    assert!(repo.login_with_email(email, "expired", None).await.is_err());
    users
        .delete_many(doc! {"_id":{"$in":[&account.account_id,&issued.credential_id]}})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_many(doc! {"accountId":&account.account_id})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("userActions")
        .delete_many(doc! {"userId":&account.account_id})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("packages")
        .delete_one(doc! {"_id":"login-package"})
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    if !saved.is_empty() {
        settings.insert_many(saved).await.unwrap();
    }
}

async fn exercise_dev_login(repo: &Repository) {
    use super::presentation::string;
    let settings = repo.db.collection::<Document>("settings");
    let users = repo.db.collection::<Document>("users");
    let ids = [
        "devAccounts",
        "organizationSettings",
        "organizationMembership",
        "preinstalledApps",
        "quotaLdapAttribute",
    ];
    let saved: Vec<Document> = settings
        .find(doc! {"_id":{"$in":ids}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    assert!(repo
        .login_with_dev_account("Alice", false, None)
        .await
        .is_err());
    for invalid in ["alice", "Alice Dev Admin", "Eve", "", "../Alice"] {
        assert!(repo
            .login_with_dev_account(invalid, true, None)
            .await
            .is_err());
    }
    assert!(users
        .find_one(doc! {"services.dev":{"$exists":true}})
        .await
        .unwrap()
        .is_none());
    let login = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap();
    let alice = repo.authorize(&login.token).await.unwrap();
    let alice_credential = hash("dev:Alice Dev Admin");
    assert_eq!(alice.name, "Alice Dev Admin");
    assert_eq!(string(&alice.user, "profile.handle"), "alice");
    assert_eq!(string(&alice.user, "profile.pronoun"), "female");
    assert_eq!(string(&alice.user, "signupKey"), "devAccounts");
    assert!(alice.user.get_bool("isAdmin").unwrap());
    assert!(!alice.user.contains_key("hasCompletedSignup"));
    let mut account_ids = vec![alice.account_id.clone()];
    let mut credential_ids = vec![alice_credential.clone()];
    // Existing authority and customized profiles must not be reset by a login.
    users
        .update_one(
            doc! {"_id":&alice.account_id},
            doc! {"$set":{"isAdmin":false,"profile.name":"Existing Alice"}},
        )
        .await
        .unwrap();
    // The credential still has its original admin flag; the account is demoted.
    let reopened = repo
        .login_with_dev_account("Alice", true, Some(&login.token))
        .await
        .unwrap();
    let existing = repo.authorize(&reopened.token).await.unwrap();
    assert_eq!(existing.account_id, alice.account_id);
    assert_eq!(existing.name, "Existing Alice");
    assert!(!existing.user.get_bool("isAdmin").unwrap());
    assert!(repo.session(&login.token).await.is_err());
    settings
        .insert_one(doc! {"_id":"devAccounts","value":false})
        .await
        .unwrap();
    assert!(repo
        .login_with_dev_account("Alice", true, None)
        .await
        .is_err());
    assert!(repo
        .login_with_dev_account("Bob", true, None)
        .await
        .is_err());
    settings
        .update_one(doc! {"_id":"devAccounts"}, doc! {"$set":{"value":true}})
        .await
        .unwrap();
    for (name, pronoun) in [("Bob", "male"), ("Carol", "female")] {
        let login = repo
            .login_with_dev_account(name, false, None)
            .await
            .unwrap();
        let account = repo.authorize(&login.token).await.unwrap();
        assert_eq!(string(&account.user, "profile.pronoun"), pronoun);
        assert!(!account.user.contains_key("isAdmin"));
        account_ids.push(account.account_id);
        credential_ids.push(hash(&format!("dev:{name} Dev User")));
    }
    users
        .update_one(
            doc! {"_id":&alice.account_id},
            doc! {"$set":{"suspended":{"admin":true}}},
        )
        .await
        .unwrap();
    assert!(repo
        .login_with_dev_account("Alice", true, None)
        .await
        .is_err());
    users.update_one(doc!{"_id":&alice.account_id},doc!{"$unset":{"suspended":""},"$set":{"loginCredentials":[],"nonloginCredentials":[{"id":&alice_credential}]}}).await.unwrap();
    assert!(repo
        .login_with_dev_account("Alice", true, None)
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":&alice.account_id},
            doc! {"$set":{"loginCredentials":[{"id":&alice_credential}],"nonloginCredentials":[]}},
        )
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":&alice_credential},
            doc! {"$set":{"suspended":{"admin":true}}},
        )
        .await
        .unwrap();
    assert!(repo
        .login_with_dev_account("Alice", true, None)
        .await
        .is_err());
    users
        .update_one(
            doc! {"_id":&alice_credential},
            doc! {"$unset":{"suspended":""}},
        )
        .await
        .unwrap();
    settings
        .insert_one(doc! {"_id":"organizationSettings","value":{"disallowGuests":true}})
        .await
        .unwrap();
    assert!(repo
        .login_with_dev_account("Bob", true, None)
        .await
        .is_err());
    assert!(repo
        .login_with_dev_account("Dave", true, None)
        .await
        .is_err());
    assert!(users
        .find_one(doc! {"services.dev.name":"Dave Dev User"})
        .await
        .unwrap()
        .is_none());
    settings
        .delete_one(doc! {"_id":"organizationSettings"})
        .await
        .unwrap();
    let dave = hash("dev:Dave Dev User");
    users.insert_one(doc!{"_id":&dave,"type":"credential","profile":{"name":"Custom Dave","handle":"custom","pronoun":"robot"},"services":{"dev":{"name":"Dave Dev User","isAdmin":false,"hasCompletedSignup":true}}}).await.unwrap();
    let login = repo
        .login_with_dev_account("Dave", true, None)
        .await
        .unwrap();
    let account = repo.authorize(&login.token).await.unwrap();
    assert_eq!(account.name, "Custom Dave");
    assert_eq!(string(&account.user, "profile.handle"), "custom");
    assert_eq!(string(&account.user, "profile.pronoun"), "robot");
    assert!(account.user.get_bool("hasCompletedSignup").unwrap());
    account_ids.push(account.account_id);
    credential_ids.push(dave);
    let (a, b) = tokio::join!(
        repo.login_with_dev_account("Alice", true, None),
        repo.login_with_dev_account("Alice", true, None)
    );
    for result in [a.unwrap(), b.unwrap()] {
        assert_eq!(
            repo.authorize(&result.token).await.unwrap().account_id,
            alice.account_id
        );
    }
    assert_eq!(
        users
            .count_documents(doc! {"loginCredentials.id":&alice_credential})
            .await
            .unwrap(),
        1
    );
    users
        .delete_many(doc! {"_id":{"$in":([account_ids.clone(),credential_ids].concat())}})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_many(doc! {"accountId":{"$in":&account_ids}})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("userActions")
        .delete_many(doc! {"userId":{"$in":&account_ids}})
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    if !saved.is_empty() {
        settings.insert_many(saved).await.unwrap();
    }
}

async fn check_http_grant_configuration(
    repo: &Repository,
    login: &str,
    account_id: &str,
    proof: crate::oauth::HttpProof,
) {
    let provider = proof.provider;
    let configs = repo
        .db
        .collection::<Document>("meteor_accounts_loginServiceConfiguration");
    let settings = repo.db.collection::<Document>("settings");
    let grain = "oauth-requesting-grain";
    let lease = "ro-oauth-request";
    repo.db
        .collection::<Document>("grains")
        .insert_one(doc! {
            "_id":grain, "userId":account_id, "identityId":hash(grain),
        })
        .await
        .unwrap();
    repo.db
        .collection::<Document>("sessions")
        .insert_one(doc! {
            "_id":lease, "grainId":grain, "userId":account_id, "identityId":hash(grain),
            "rustShellSession":true, "rustOwnerLogin":hash(login),
            "rustShellLeaseExpires":DateTime::now().timestamp_millis()+60_000,
        })
        .await
        .unwrap();
    let chain = [lease.to_owned()];
    let choice = super::ServiceChoice::Http {
        url: if provider == crate::oauth::Provider::Github {
            "https://api.github.com"
        } else {
            "https://www.googleapis.com"
        }
        .into(),
        credential: Some(proof),
    };
    let token = super::new_sturdy_ref().unwrap();
    let issue = || repo.issue_service(login, &chain, &choice, "", &token);
    configs
        .update_one(
            doc! {"service":provider.name()},
            doc! {"$set":{"secret":"changed-before-grant"}},
        )
        .await
        .unwrap();
    assert!(matches!(Box::pin(issue()).await, Err(Error::Invalid(_))));
    configs
        .update_one(
            doc! {"service":provider.name()},
            doc! {"$set":{"secret":"test-secret"}},
        )
        .await
        .unwrap();
    Box::pin(issue()).await.unwrap();
    let grants = repo.db.collection::<Document>("apiTokens");
    assert_eq!(
        grants
            .delete_one(doc! {"_id":super::token_hash(&token)})
            .await
            .unwrap()
            .deleted_count,
        1
    );
    settings
        .update_one(doc! {"_id":provider.name()}, doc! {"$set":{"value":false}})
        .await
        .unwrap();
    assert!(matches!(Box::pin(issue()).await, Err(Error::Invalid(_))));
    assert!(grants
        .find_one(doc! {"_id":super::token_hash(&token)})
        .await
        .unwrap()
        .is_none());
    repo.discard_account_session(lease).await.unwrap();
    repo.db
        .collection::<Document>("grains")
        .delete_one(doc! {"_id":grain})
        .await
        .unwrap();
}

async fn exercise_oauth_login(
    repo: &Repository,
    session: &crate::session::Session,
    provider: crate::oauth::Provider,
) {
    use super::presentation::string;
    use crate::oauth::{Completion, Provider, Service};
    use axum::{
        extract::Form,
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let root = repo.authorize(&session.token).await.unwrap();
    repo.db.collection::<Document>("users").update_one(
        doc! {"_id":"github-test-existing-login"},
        doc! {"$setOnInsert":{"type":"credential","profile":{},"services":{"dev":{"name":"Existing login"}}}},
    ).upsert(true).await.unwrap();
    repo.db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":&root.account_id},
            doc! {"$addToSet":{"loginCredentials":{"id":"github-test-existing-login"}}},
        )
        .await
        .unwrap();
    let settings = repo.db.collection::<Document>("settings");
    let configs = repo
        .db
        .collection::<Document>("meteor_accounts_loginServiceConfiguration");
    let ids = [
        provider.name(),
        "organizationSettings",
        "organizationMembership",
        "preinstalledApps",
        "quotaLdapAttribute",
    ];
    let saved: Vec<Document> = settings
        .find(doc! {"_id":{"$in":ids}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let saved_config = configs
        .find_one(doc! {"service":provider.name()})
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    configs
        .delete_many(doc! {"service":provider.name()})
        .await
        .unwrap();
    settings
        .insert_one(doc! {"_id":provider.name(),"value":true})
        .await
        .unwrap();
    configs
        .insert_one(doc! {"service":provider.name(),"clientId":"test-client","secret":"test-secret","loginUrlParameters":{"prompt":"select_account","hd":"example.test","state":"forged","code_challenge":"forged","response_type":"token"}})
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let challenge = Arc::new(std::sync::Mutex::new(String::new()));
    let expected_challenge = challenge.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let provider_entered = entered.clone();
    let provider_release = release.clone();
    let router=Router::new().route("/token",post(move |Form(form):Form<std::collections::HashMap<String,String>>| {
        let counter=counter.clone();let challenge=expected_challenge.clone();
        let entered=provider_entered.clone();let release=provider_release.clone();async move {
            counter.fetch_add(1,Ordering::SeqCst);
            assert_eq!(form["client_id"],"test-client");assert_eq!(form["client_secret"],"test-secret");
            if form["code"] == "delayed-code" {entered.notify_one();release.notified().await;}
            else {assert_eq!(form["code"],"test-code");}
            assert_eq!(form["redirect_uri"],format!("https://main.test/_oauth/{}",provider.name()));
            if provider == Provider::Google {assert_eq!(form["grant_type"],"authorization_code");}
            assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),*challenge.lock().unwrap());
            Json(serde_json::json!({"access_token":"test-access-token","token_type":"bearer","expires_in":3600,"scope":"email profile","refresh_token":"keep-refresh-token","id_token":"opaque-untrusted-id-token"}))
        }
    })).route("/user",get(|headers:HeaderMap|async move {
        assert_eq!(headers["authorization"],"Bearer test-access-token");
        Json(serde_json::json!({"id":82901,"login":"native-github","name":"GitHub Person","email":"public@example.test","avatar_url":null,"company":null,"blog":null,"location":null,"bio":null}))
    })).route("/userinfo",get(|headers:HeaderMap|async move {
        assert_eq!(headers["authorization"],"Bearer test-access-token");
        Json(serde_json::json!({"id":"82901","name":"Google Person","email":"verified@example.test","verified_email":true,"hd":"example.test"}))
    })).route("/user/emails",get(||async {Json(serde_json::json!([
        {"email":"verified@example.test","verified":true,"primary":true},
        {"email":"unverified@example.test","verified":false,"primary":false}
    ]))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let oauth = Service::test_provider(&base, provider);
    let start = oauth.start(repo, "login:owner").await.unwrap();
    let key = start.request.as_str();
    let url = reqwest::Url::parse(start.url.as_str()).unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        params["scope"],
        if provider == Provider::Github {
            "user:email"
        } else {
            "email profile"
        }
    );
    if provider == Provider::Google {
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["prompt"], "select_account");
        assert_eq!(params["hd"], "example.test");
    }
    assert_ne!(params["code_challenge"], "forged");
    assert_eq!(params["state"], key);
    assert_eq!(params["code_challenge_method"], "S256");
    *challenge.lock().unwrap() = params["code_challenge"].clone();
    assert!(matches!(
        oauth.finish(repo, "login:owner", key).await.unwrap(),
        Completion::Pending
    ));
    assert!(oauth.finish(repo, "login:other", key).await.is_err());
    oauth.cancel("login:other", key);
    let (a, b) = tokio::join!(
        oauth.callback(repo, key, Some("test-code")),
        oauth.callback(repo, key, Some("test-code"))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let receipt = a.or(b).unwrap().unwrap();
    assert!(matches!(
        oauth.finish(repo, "login:owner", key).await.unwrap(),
        Completion::Pending
    ));
    oauth
        .confirm(key, &receipt, &["login:owner".into()])
        .unwrap();
    assert!(oauth
        .confirm(key, &receipt, &["login:owner".into()])
        .is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let Completion::Verified(identity) = oauth.finish(repo, "login:owner", key).await.unwrap()
    else {
        panic!("missing identity")
    };
    assert!(oauth.finish(repo, "login:owner", key).await.is_err());
    assert!(oauth.callback(repo, key, Some("test-code")).await.is_err());
    // Finish has returned a verified proof, but the administrator can still
    // replace the client before either publication transaction starts.
    let selector = doc! {"service":provider.name()};
    configs
        .update_one(selector.clone(), doc! {"$set":{"secret":"rotated"}})
        .await
        .unwrap();
    assert!(repo.login_with_oauth(&identity, None).await.is_err());
    assert!(repo
        .link_provider_credential(&session.token, super::ProviderIdentity::OAuth(&identity))
        .await
        .is_err());
    configs
        .update_one(selector, doc! {"$set":{"secret":"test-secret"}})
        .await
        .unwrap();
    let login = repo.login_with_oauth(&identity, None).await.unwrap();
    let account = repo.authorize(&login.token).await.unwrap();
    assert_eq!(
        account.name,
        if provider == Provider::Github {
            "GitHub Person"
        } else {
            "Google Person"
        }
    );
    assert!(!account.user.contains_key("isAdmin"));
    assert!(!account.user.contains_key("signupKey"));
    let credential = hash(&format!("{}:82901", provider.name()));
    let view = repo.account_settings(&login.token).await.unwrap();
    assert!(view
        .emails
        .iter()
        .any(|e| e.email == "verified@example.test" && e.verified));
    assert!(!view
        .emails
        .iter()
        .any(|e| e.email == "unverified@example.test" && e.verified));
    assert!(!view
        .emails
        .iter()
        .any(|e| e.email == "public@example.test" && e.verified));
    let mut identity = identity;
    if let crate::oauth::Verified::Google(google) = &mut *identity {
        google.refresh_token = None;
        google.identity.email = "changed@example.test".into();
        google.identity.verified_email = false;
    }
    let repeated = Box::pin(repo.login_with_oauth(&identity, Some(&login.token)))
        .await
        .unwrap();
    assert_eq!(
        repo.authorize(&repeated.token).await.unwrap().account_id,
        account.account_id
    );
    assert!(repo.session(&login.token).await.is_err());
    if provider == Provider::Google {
        let stored = repo
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":&credential})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            string(&stored, "services.google.refreshToken"),
            "keep-refresh-token"
        );
        assert_eq!(string(&stored, "services.google.id"), "82901");
        assert_eq!(
            string(&stored, "services.google.email"),
            "changed@example.test"
        );
        assert_eq!(string(&stored, "services.google.hd"), "example.test");
        assert!(!repo
            .account_settings(&repeated.token)
            .await
            .unwrap()
            .emails
            .iter()
            .any(|e| e.email == "changed@example.test" && e.verified));
    }

    if let crate::oauth::Verified::Google(google) = &*identity {
        settings
            .insert_one(doc! {"_id":"organizationSettings","value":{"disallowGuests":true}})
            .await
            .unwrap();
        settings.insert_one(doc! {"_id":"organizationMembership","value":{"google":{"enabled":true,"domain":"example.test"}}}).await.unwrap();
        let member = repo.login_with_oauth(&identity, None).await.unwrap();
        repo.revoke(&member.token).await.unwrap();
        let mut outsider = google.clone();
        outsider.identity.hd = None;
        outsider.identity.email = "pretend@example.test".into();
        outsider.identity.verified_email = true;
        assert!(
            matches!(
                repo.login_with_oauth(&crate::oauth::Verified::Google(outsider.clone()), None)
                    .await,
                Err(Error::OrganizationMembershipRequired)
            ),
            "An email suffix must not replace Google's hosted domain"
        );
        outsider.identity.id = "new-outside-google".into();
        assert!(matches!(
            repo.login_with_oauth(&crate::oauth::Verified::Google(outsider), None)
                .await,
            Err(Error::Invalid("User not in organization."))
        ));
        assert!(repo
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":hash("google:new-outside-google")})
            .await
            .unwrap()
            .is_none());
        settings
            .delete_many(doc! {"_id":{"$in":["organizationSettings","organizationMembership"]}})
            .await
            .unwrap();
    }

    repo.db.client().database("admin").run_command(doc! {
        "configureFailPoint":"failCommand","mode":{"times":1},"data":{
            "failCommands":["findAndModify"],"errorCode":112,"errorLabels":["TransientTransactionError"]
        }
    }).await.unwrap();
    let linked = repo
        .link_provider_credential(
            &session.token,
            crate::repository::ProviderIdentity::OAuth(&identity),
        )
        .await
        .unwrap();
    assert!(linked
        .credentials
        .iter()
        .any(|c| c.id == credential && c.login));
    assert!(repo.session(&repeated.token).await.is_err());
    let reopened = repo.login_with_oauth(&identity, None).await.unwrap();
    assert_eq!(
        repo.session(&reopened.token).await.unwrap().account.key,
        repo.session(&session.token).await.unwrap().account.key
    );
    repo.change_credential(
        &session.token,
        &credential,
        crate::domain::CredentialChange::SetLoginAllowed(false),
    )
    .await
    .unwrap();
    assert!(repo.login_with_oauth(&identity, None).await.is_err());
    repo.change_credential(
        &session.token,
        &credential,
        crate::domain::CredentialChange::Unlink,
    )
    .await
    .unwrap();
    for mode in ["cancel", "expire", "deny", "disable", "rotate"] {
        let start = oauth.start(repo, "owner").await.unwrap();
        let key = start.request.as_str();
        match mode {
            "cancel" => oauth.cancel("owner", key),
            "expire" => oauth.expire_for_test(key),
            "deny" => {
                oauth.callback(repo, key, None).await.unwrap();
            }
            "disable" => {
                settings
                    .update_one(doc! {"_id":provider.name()}, doc! {"$set":{"value":false}})
                    .await
                    .unwrap();
            }
            "rotate" => {
                configs
                    .update_one(
                        doc! {"service":provider.name()},
                        doc! {"$set":{"secret":"changed"}},
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        if matches!(mode, "disable" | "rotate") {
            assert!(matches!(
                oauth.finish(repo, "owner", key).await.unwrap(),
                Completion::Pending
            ));
            assert!(oauth
                .callback(repo, key, Some("test-code"))
                .await
                .unwrap()
                .is_none());
        }
        assert!(oauth.finish(repo, "owner", key).await.is_err());
        settings
            .update_one(doc! {"_id":provider.name()}, doc! {"$set":{"value":true}})
            .await
            .unwrap();
        configs
            .update_one(
                doc! {"service":provider.name()},
                doc! {"$set":{"secret":"test-secret"}},
            )
            .await
            .unwrap();
        assert!(oauth.callback(repo, key, Some("test-code")).await.is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let delayed = oauth.start(repo, "owner").await.unwrap();
    let key = delayed.request.as_str();
    let url = reqwest::Url::parse(delayed.url.as_str()).unwrap();
    *challenge.lock().unwrap() = url
        .query_pairs()
        .find(|(k, _)| k == "code_challenge")
        .unwrap()
        .1
        .into_owned();
    let (callback, ()) = tokio::join!(oauth.callback(repo, key, Some("delayed-code")), async {
        entered.notified().await;
        oauth.cancel("owner", key);
        release.notify_one();
    });
    assert!(
        callback.is_err(),
        "Cancellation must discard an in-flight result"
    );
    assert!(oauth.finish(repo, "owner", key).await.is_err());
    let restarted = Service::test_provider(&base, provider);
    assert!(restarted
        .callback(repo, key, Some("test-code"))
        .await
        .is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let auth = oauth
        .start_http(repo, "powerbox:one", "link:owner", &["read-api".into()])
        .await
        .unwrap();
    let params: std::collections::HashMap<_, _> = reqwest::Url::parse(&auth.url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(params["scope"], "read-api");
    if provider == Provider::Google {
        assert_eq!(params["access_type"], "offline");
        assert_eq!(params["prompt"], "consent");
    }
    *challenge.lock().unwrap() = params["code_challenge"].clone();
    assert!(oauth
        .finish_http("powerbox:one", &auth.request)
        .unwrap()
        .is_none());
    let receipt = oauth
        .callback(repo, &auth.request, Some("test-code"))
        .await
        .unwrap()
        .unwrap();
    oauth
        .confirm(&auth.request, &receipt, &["link:owner".into()])
        .unwrap();
    assert!(oauth
        .finish(repo, "powerbox:one", &auth.request)
        .await
        .is_err());
    assert!(oauth
        .finish_http("powerbox:sibling", &auth.request)
        .is_err());
    let proof = oauth
        .finish_http("powerbox:one", &auth.request)
        .unwrap()
        .unwrap();
    assert!(
        matches!(&proof.credential, crate::oauth::HttpCredential::Refresh(value) if value == "keep-refresh-token")
    );
    assert!(oauth.finish_http("powerbox:one", &auth.request).is_err());
    Box::pin(check_http_grant_configuration(
        repo,
        &session.token,
        &root.account_id,
        proof,
    ))
    .await;
    assert!(repo.login_with_oauth(&identity, None).await.is_err());
    assert!(repo
        .link_provider_credential(
            &session.token,
            crate::repository::ProviderIdentity::OAuth(&identity)
        )
        .await
        .is_err());
    repo.db
        .collection::<Document>("users")
        .delete_one(doc! {"_id":credential})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("userActions")
        .delete_many(doc! {"userId":&account.account_id})
        .await
        .unwrap();
    repo.db
        .collection::<Document>("rustShellLinkedSessions")
        .delete_many(doc! {"$or":[{"accountId":&account.account_id},{"_id":hash(&reopened.token)}]})
        .await
        .unwrap();
    settings
        .delete_many(doc! {"_id":{"$in":ids}})
        .await
        .unwrap();
    if !saved.is_empty() {
        settings.insert_many(saved).await.unwrap();
    }
    configs
        .delete_many(doc! {"service":provider.name()})
        .await
        .unwrap();
    if let Some(config) = saved_config {
        configs.insert_one(config).await.unwrap();
    }
    repo.db.collection::<Document>("users").update_one(doc!{"_id":&root.account_id},doc!{"$set":{"loginCredentials":root.user.get_array("loginCredentials").unwrap().clone(),"nonloginCredentials":root.user.get_array("nonloginCredentials").cloned().unwrap_or_default()}}).await.unwrap();
    server.abort();
}

async fn check_powerbox_email_choices(repo: &Repository, login: &str, lease: &str) {
    use crate::sandstorm_capnp::{
        email_capnp::verified_email, powerbox_capnp::powerbox_descriptor,
    };
    use capnp::traits::HasTypeId;
    let mut msg = capnp::message::Builder::new_default();
    let mut tag = msg
        .init_root::<powerbox_descriptor::Builder>()
        .init_tags(1)
        .get(0);
    tag.set_id(verified_email::Client::TYPE_ID);
    let mut filter = tag
        .init_value()
        .init_as::<verified_email::powerbox_tag::Builder>();
    filter.set_verifier_id(b"restricted");
    filter.set_domain("example.test");
    let mut packed = Vec::new();
    capnp::serialize_packed::write_message(&mut packed, &msg).unwrap();
    let descriptors = [base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        packed,
    )];
    let chain = [lease.to_owned()];
    let tokens = repo.db.collection::<Document>("apiTokens");
    let users = repo.db.collection::<Document>("users");
    tokens.insert_one(doc!{"_id":"email-choice-verifier","frontendRef":{"emailVerifier":{"id":"cmVzdHJpY3RlZA==","services":["github"]}}}).await.unwrap();
    users.insert_one(doc!{"_id":"choice-github","services":{"github":{"emails":[
        {"email":"one@example.test","verified":true},{"email":"unverified@example.test","verified":false},{"email":"two@elsewhere.test","verified":true}
    ]}}}).await.unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$addToSet":{"nonloginCredentials":{"id":"choice-github"}}},
        )
        .await
        .unwrap();
    let choices = repo
        .powerbox_grains(login, &chain, &descriptors)
        .await
        .unwrap();
    assert!(!choices.payment_source && !choices.payment_acceptor);
    let (query, choices) = choices.email.unwrap();
    assert!(!choices.add);
    assert_eq!(
        choices.addresses.into_iter().collect::<Vec<_>>(),
        ["one@example.test"]
    );
    let issue = || {
        repo.issue_email_proof(
            login,
            &chain,
            &query,
            "one@example.test",
            None,
            "email-choice-proof",
        )
    };
    let returned = Box::pin(issue()).await.unwrap();
    let descriptor = crate::powerbox::descriptor::decode_descriptor(&returned).unwrap();
    let tags = descriptor
        .get_root::<powerbox_descriptor::Reader>()
        .unwrap()
        .get_tags()
        .unwrap();
    let tag = tags
        .get(0)
        .get_value()
        .get_as::<verified_email::powerbox_tag::Reader>()
        .unwrap();
    assert_eq!(tag.get_verifier_id().unwrap(), b"restricted");
    assert!(!tag.has_address() && !tag.has_domain());
    repo.discard_powerbox_grant(lease, "email-choice-proof")
        .await
        .unwrap();
    users
        .update_one(
            doc! {"_id":"alice"},
            doc! {"$pull":{"nonloginCredentials":{"id":"choice-github"}}},
        )
        .await
        .unwrap();
    assert!(Box::pin(issue()).await.is_err());
    users
        .delete_one(doc! {"_id":"choice-github"})
        .await
        .unwrap();
    tokens
        .delete_one(doc! {"_id":"email-choice-verifier"})
        .await
        .unwrap();
}

async fn check_identity_choices(repo: &Repository, login: &str, lease: &str) {
    use crate::sandstorm_capnp::{identity_capnp::identity, powerbox_capnp::powerbox_descriptor};
    use capnp::traits::HasTypeId;
    let mut msg = capnp::message::Builder::new_default();
    let mut tag = msg
        .init_root::<powerbox_descriptor::Builder>()
        .init_tags(1)
        .get(0);
    tag.set_id(identity::Client::TYPE_ID);
    tag.init_value()
        .init_as::<identity::powerbox_tag::Builder>()
        .init_permissions(1)
        .set(0, true);
    let mut packed = Vec::new();
    capnp::serialize_packed::write_message(&mut packed, &msg).unwrap();
    let descriptors = [base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        packed,
    )];
    let chain = [lease.to_owned()];
    let users = repo.db.collection::<Document>("users");
    let contacts = repo.db.collection::<Document>("contacts");
    let grains = repo.db.collection::<Document>("grains");
    let old = grains
        .find_one(doc! {"_id":"owned"})
        .await
        .unwrap()
        .unwrap()
        .remove("cachedViewInfo");
    let info = doc! {"permissions":[{"name":"edit"}],"roles":[{"title":{"defaultText":"Viewer"},"permissions":[false]},{"title":{"defaultText":"Editor"},"permissions":[true]}]};
    grains
        .update_one(doc! {"_id":"owned"}, doc! {"$set":{"cachedViewInfo":info}})
        .await
        .unwrap();
    users
        .insert_one(
            doc! {"_id":"identity-choice","loginCredentials":[],"profile":{"name":"Contact"}},
        )
        .await
        .unwrap();
    let contact = doc! {"ownerId":"alice","accountId":"identity-choice"};
    contacts.insert_one(contact.clone()).await.unwrap();
    let choices = repo
        .powerbox_grains(login, &chain, &descriptors)
        .await
        .unwrap();
    assert!(!choices.payment_source && !choices.payment_acceptor);
    let (choice, card) = choices
        .services
        .into_iter()
        .find(|(_, c)| c.title == "Contact")
        .unwrap();
    let roles = &card.roles;
    assert_eq!(
        roles.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["1", "all"]
    );
    let issue = |role| repo.issue_service(login, &chain, &choice, role, "identity-choice-token");
    assert!(Box::pin(issue("0")).await.is_err());
    // Same role index, title, and bits now name a different permission.
    grains
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$set":{"cachedViewInfo.permissions.0.name":"publish"}},
        )
        .await
        .unwrap();
    let stale = Box::pin(issue("1")).await;
    assert!(
        matches!(
            stale,
            Err(Error::Invalid(
                "The grain’s permissions have changed. Choose the person again."
            ))
        ),
        "{stale:?}"
    );
    grains
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$set":{"cachedViewInfo.permissions.0.name":"edit"}},
        )
        .await
        .unwrap();
    grains
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$set":{"cachedViewInfo.roles.1.obsolete":true}},
        )
        .await
        .unwrap();
    assert!(Box::pin(issue("1")).await.is_err());
    contacts.delete_one(contact).await.unwrap();
    assert!(Box::pin(issue("all")).await.is_err());
    assert_eq!(repo.db.collection::<Document>("apiTokens").count_documents(doc!{"$or":[{"_id":token_hash("identity-choice-token")},{"owner.user.accountId":"identity-choice"}]}).await.unwrap(),0);
    let restore = old.map_or_else(
        || doc! {"$unset":{"cachedViewInfo":1}},
        |v| doc! {"$set":{"cachedViewInfo":v}},
    );
    grains
        .update_one(doc! {"_id":"owned"}, restore)
        .await
        .unwrap();
    users
        .delete_one(doc! {"_id":"identity-choice"})
        .await
        .unwrap();
}

async fn check_email_proof_seal(repo: &Repository) {
    let tokens = repo.db.collection::<Document>("apiTokens");
    let token = "staged-email-proof";
    let hash = token_hash(token);
    let proof = doc! {"_id":&hash,"owner":{"clientPowerboxOffer":{"sessionId":"current-stage"}},
    "frontendRef":{"verifiedEmail":{"tabId":"01","address":"alice@example.test"}}};
    tokens.insert_one(proof).await.unwrap();
    let verifier = doc! {};
    let verify = |stage| repo.verify_email_proof(&verifier, stage, token, "01", None);
    assert!(Box::pin(verify("another-stage")).await.is_err());
    assert_eq!(
        Box::pin(verify("current-stage")).await.unwrap(),
        "alice@example.test"
    );
    assert!(Box::pin(verify("current-stage")).await.is_err());
    assert_eq!(tokens.count_documents(doc! {"_id":hash}).await.unwrap(), 0);
}

async fn check_network_choices(repo: &Repository, login: &str, lease: &str) {
    use super::powerbox::network::NetworkChoice::{Interface, Plain, Tls};
    let users = repo.db.collection::<Document>("users");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let modes = [Interface, Plain, Tls];
    let descriptors = modes.map(|m| m.descriptor().unwrap());
    let chain = [lease.to_owned()];
    let discover = || repo.powerbox_grains(login, &chain, &descriptors);
    let previous = users
        .find_one_and_update(doc! {"_id":"alice"}, doc! {"$set":{"isAdmin":true}})
        .await
        .unwrap()
        .unwrap();
    let choices = Box::pin(discover()).await.unwrap();
    assert!(!choices.payment_source && !choices.payment_acceptor);
    assert_eq!(choices.services.len(), modes.len());
    for (i, ((choice, _), expected)) in choices.services.iter().zip(&descriptors).enumerate() {
        let token = format!("network-choice-{i}");
        let returned = Box::pin(repo.issue_service(login, &chain, choice, "", &token))
            .await
            .unwrap();
        assert_eq!(&returned, expected);
        let row = tokens
            .find_one(doc! {"_id":token_hash(&token)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.get("requirements"),
            doc! {"requirements":[{"userIsAdmin":"alice"}]}.get("requirements")
        );
        assert_eq!(
            row.get_document("frontendRef").unwrap(),
            &modes[i].reference()
        );
        assert_eq!(
            super::presentation::string(&row, "owner.clientPowerboxRequest.grainId"),
            "owned"
        );
    }
    users
        .update_one(doc! {"_id":"alice"}, doc! {"$unset":{"isAdmin":1}})
        .await
        .unwrap();
    let hidden = Box::pin(discover()).await.unwrap();
    assert!(hidden.services.is_empty() && !hidden.payment_source && !hidden.payment_acceptor);
    // Recheck an acceptor selected before admin privileges were removed.
    let payment_query = [
        "EAZQAQEAABEBF1EEAQH/Edm7KYfjYtUAAAA=".to_owned(),
        "EAZQAQEAABEBF1EEAQH/cO0kcTUsafkAAAA=".to_owned(),
    ];
    let payments = Box::pin(repo.powerbox_grains(login, &chain, &payment_query))
        .await
        .unwrap();
    assert!(payments.payment_source && !payments.payment_acceptor);
    let acceptor = ServiceChoice::PaymentAcceptor {
        sender: "Billing".into(),
        return_address: "billing@example.test".into(),
        settings_url: String::new(),
    };
    assert!(matches!(
        Box::pin(repo.issue_service(login, &chain, &acceptor, "", "demoted-network-choice")).await,
        Err(Error::Forbidden)
    ));
    for (choice, _) in &choices.services {
        assert!(matches!(
            Box::pin(repo.issue_service(login, &chain, choice, "", "demoted-network-choice")).await,
            Err(Error::Forbidden)
        ));
    }
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":token_hash("demoted-network-choice")})
            .await
            .unwrap(),
        0
    );
    if let Some(value) = previous.get("isAdmin") {
        users
            .update_one(doc! {"_id":"alice"}, doc! {"$set":{"isAdmin":value}})
            .await
            .unwrap();
    }
}

async fn check_api_token_keepalive(repo: &Repository) {
    let secret = "keepalive-test";
    let hash = token_hash(secret);
    let key = doc! {"_id":&hash};
    let tokens = repo.db.collection::<Document>("apiTokens");
    assert!(!repo.keepalive_api_token(secret, 1000).await.unwrap());
    let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 60_000);
    for (fields, valid) in [
        (doc! {}, true),
        (doc! {"grainId":["owned"],"expiresIfUnused":expires}, false),
        (doc! {"owner":{"webkey":null},"expiresIfUnused":null}, true),
        (doc! {"owner":{"user":{"accountId":"alice"}}}, false),
        (doc! {"revoked":true}, false),
        (doc! {"suspended":true}, false),
        (doc! {"trashed":DateTime::now()}, false),
        (doc! {"objectId":"saved"}, false),
        (doc! {"frontendRef":{"identity":"alice"}}, false),
        (doc! {"expiresIfUnused":DateTime::now()}, false),
        (doc! {"expires":DateTime::now()}, false),
        (doc! {"expires":"invalid"}, false),
    ] {
        let mut row = key.clone();
        row.insert("grainId", "owned");
        row.extend(fields);
        tokens.insert_one(&row).await.unwrap();
        assert_eq!(repo.keepalive_api_token(secret, 1000).await.unwrap(), valid);
        assert_eq!(
            repo.api_session_grant(&mut repo.gateway_snapshot().await.unwrap(), &hash)
                .await
                .unwrap()
                .is_some(),
            valid
        );
        assert_eq!(
            tokens.find_one_and_delete(key.clone()).await.unwrap(),
            Some(row)
        );
    }
    for (grain, parent, denial) in [
        ("owned", None, None),
        ("owned", Some("missing-parent"), Some(403)),
        ("trash", None, Some(410)),
        ("missing-grain", None, Some(401)),
    ] {
        let mut row = doc! {"_id":&hash,"grainId":grain,"accountId":"alice","roleAssignment":{"allAccess":null}};
        if let Some(parent) = parent {
            row.insert("parentToken", parent);
        }
        tokens.insert_one(row).await.unwrap();
        let status = match Box::pin(repo.api_launch(&hash)).await {
            Ok(_) => None,
            Err(super::ApiOpenError::Denied(code)) => Some(code),
            Err(e) => panic!("API launch failed: {e:?}"),
        };
        assert_eq!(status, denial);
        tokens.delete_one(key.clone()).await.unwrap();
    }
    for sharing in [false, true] {
        let mut row = key.clone();
        row.extend(
            doc! {"grainId":"owned","accountId":"alice","forSharing":sharing,
            "expires":expires,"expiresIfUnused":expires},
        );
        tokens.insert_one(row).await.unwrap();
        let launch = Box::pin(repo.api_launch(&hash)).await.unwrap();
        assert_eq!(launch.start.grain, "owned");
        assert_eq!(launch.account.as_deref(), (!sharing).then_some("alice"));
        assert_eq!(launch.expires, expires.timestamp_millis());
        let info = Document::new();
        let proof = Box::pin(repo.session_proof(&hash, &launch, info.clone(), 0))
            .await
            .unwrap();
        let admission = proof.bearer_admission();
        let (admitted, renewed) = tokio::join!(
            Box::pin(repo.admit_gateway_bearer(&hash, &launch, &info, &[], &admission)),
            repo.keepalive_api_token(secret, 60_000)
        );
        admitted.unwrap();
        assert!(renewed.unwrap());
        let row = tokens
            .find_one_and_delete(key.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(!row.contains_key("expiresIfUnused"));
    }
}

async fn check_powerbox_webkeys(repo: &Repository, login: &str, lease: &str) {
    Box::pin(check_network_choices(repo, login, lease)).await;
    Box::pin(check_email_proof_seal(repo)).await;
    Box::pin(check_identity_choices(repo, login, lease)).await;
    Box::pin(check_powerbox_email_choices(repo, login, lease)).await;
    let chain = [lease.to_owned()];
    let tokens = repo.db.collection::<Document>("apiTokens");
    let root = token_hash("powerbox-webkey-root");
    let parent = token_hash("powerbox-webkey-parent");
    let child_key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let child = token_hash(child_key);
    let source = "powerbox-webkey-parent";
    let expires = DateTime::from_millis(DateTime::now().timestamp_millis() + 60_000);
    tokens.insert_many([
        doc! {"_id":&root,"accountId":"alice","grainId":"owned","roleAssignment":{"none":null},"expiresIfUnused":expires},
        doc! {"_id":&parent,"accountId":"alice","grainId":"owned","parentToken":&root,"expiresIfUnused":expires,"owner":{"webkey":null}},
    ]).await.unwrap();
    let redeem = || repo.seed_powerbox_grant(login, &chain, source, child_key);
    Box::pin(redeem()).await.unwrap();
    let requirement =
        doc! {"permissionsHeld":{"grainId":"owned","accountId":"alice","permissions":[]}};
    let claim = || repo.claim_powerbox(lease, "owned", child_key, &requirement);
    let Claim::View { template } = Box::pin(claim()).await.unwrap() else {
        panic!("expected native restricted grain view");
    };
    assert_eq!(template.get_str("grainId").unwrap(), "owned");
    assert_eq!(template.get_str("parentToken").unwrap(), parent);
    assert_eq!(
        template.get_document("roleAssignment").unwrap(),
        &doc! {"allAccess":null}
    );
    assert_eq!(
        template.get_array("requirements").unwrap(),
        &[Bson::Document(requirement.clone())]
    );
    assert!(!template.contains_key("owner"));
    let row = tokens.find_one(doc! {"_id":&child}).await.unwrap().unwrap();
    assert_eq!(row.get_str("parentToken").unwrap(), parent);
    assert_eq!(
        row.get_document("owner").unwrap(),
        &doc! {"clientPowerboxRequest":{"grainId":"owned","sessionId":lease}}
    );
    assert_eq!(
        tokens
            .count_documents(
                doc! {"_id":{"$in":[&parent,&root]},"expiresIfUnused":{"$exists":true}}
            )
            .await
            .unwrap(),
        0
    );
    repo.discard_powerbox_grant(lease, child_key).await.unwrap();
    let mut message = capnp::message::Builder::new_default();
    let mut seal =
        message.init_root::<crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Builder>();
    let mut user = seal.reborrow().init_user();
    user.set_account_id("alice");
    user.set_title("My saved view");
    user.set_identity_id("untrusted");
    let saved = Box::pin(repo.save_claimed_view(&template, seal.reborrow_as_reader()))
        .await
        .unwrap();
    let saved_id = token_hash(&saved);
    let saved = tokens
        .find_one(doc! {"_id":&saved_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.get_str("parentToken").unwrap(), parent);
    assert_eq!(
        presentation::at(&saved, "owner.user.title").and_then(Bson::as_str),
        Some("My saved view")
    );
    assert_eq!(
        presentation::at(&saved, "owner.user.identityId").and_then(Bson::as_str),
        Some("ab".repeat(32).as_str())
    );
    tokens.delete_one(doc! {"_id":saved_id}).await.unwrap();
    tokens
        .update_one(doc! {"_id":&root}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(Box::pin(repo.claimed_view_info(&template)).await.is_err());
    assert!(Box::pin(redeem()).await.is_err());
    tokens
        .update_one(doc! {"_id":&root}, doc! {"$unset":{"revoked":""}})
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":&parent},
            doc! {"$set":{"owner":{"grain":{"grainId":"owned"}}}},
        )
        .await
        .unwrap();
    assert!(Box::pin(redeem()).await.is_err());
    assert_eq!(
        tokens.count_documents(doc! {"_id":&child}).await.unwrap(),
        0
    );
    tokens.replace_one(doc! {"_id":&parent},doc! {"_id":&parent,"owner":{"webkey":null},"frontendRef":{"http":{"url":"https://example.test"}}}).await.unwrap();
    Box::pin(redeem()).await.unwrap();
    assert!(tokens
        .find_one(doc! {"_id":&child})
        .await
        .unwrap()
        .unwrap()
        .get_binary_generic("parentTokenKey")
        .is_ok());
    for reference in [
        doc! {"identity":"bob"},
        doc! {"http":{"url":"https://example.test"}},
        doc! {"ipNetwork":true},
        doc! {"ipInterface":true},
        doc! {"emailVerifier":{"id":"dmVyaWZpZXI=","services":[]}},
        doc! {"verifiedEmail":{"address":"bob@example.test"}},
        doc! {"notificationHandle":"notice"},
        doc! {"stripePayment":"payment"},
        doc! {"stripePaymentSource":"source"},
        doc! {"stripePaymentAcceptor":"acceptor"},
    ] {
        tokens
            .update_one(
                doc! {"_id":&parent},
                doc! {"$set":{"frontendRef":&reference}},
            )
            .await
            .unwrap();
        let claim = Box::pin(claim()).await.unwrap();
        if let Ok(account) = reference.get_str("identity") {
            let Claim::Identity(grant) = claim else {
                panic!("expected native identity")
            };
            assert_eq!(grant.account, account);
            assert_eq!(grant.template.get_str("parentToken").unwrap(), parent);
            assert!(!grant.template.contains_key("parentTokenKey"));
            continue;
        }
        if reference.contains_key("ipInterface") {
            assert!(matches!(
                claim,
                Claim::Network {
                    kind: NetworkChoice::Interface,
                    ..
                }
            ));
            continue;
        }
        if reference.contains_key("ipNetwork") {
            assert!(matches!(
                claim,
                Claim::Network {
                    kind: NetworkChoice::Plain,
                    ..
                }
            ));
            continue;
        }
        if reference.contains_key("http") {
            let Claim::Http(grant) = claim else {
                panic!("expected native HTTP driver")
            };
            assert_eq!(grant.url, "https://example.test");
            assert_eq!(
                grant.template.get_str("parentTokenKey").unwrap(),
                "powerbox-webkey-parent"
            );
            continue;
        }
        if reference.contains_key("emailVerifier") {
            let Claim::Email(EmailCapability::Verifier(EmailVerifier { id, restricted }), template) =
                claim
            else {
                panic!("expected native email verifier")
            };
            assert_eq!(id, "dmVyaWZpZXI=");
            assert!(restricted);
            assert_eq!(template.get_str("parentToken").unwrap(), parent);
            continue;
        }
        if reference.contains_key("verifiedEmail") {
            let Claim::Email(EmailCapability::Proof, template) = claim else {
                panic!("expected native email proof")
            };
            assert_eq!(template.get_str("parentToken").unwrap(), parent);
            assert!(!template.contains_key("parentTokenKey"));
            continue;
        }
        if reference.contains_key("notificationHandle") {
            let Claim::NotificationHandle(template) = claim else {
                panic!("expected native notification handle");
            };
            assert_eq!(template.get_str("parentToken").unwrap(), parent);
            assert!(!template.contains_key("parentTokenKey"));
            assert!(template
                .get_array("requirements")
                .unwrap()
                .contains(&requirement.clone().into()));
            continue;
        }
        let Claim::Platform { snapshot } = claim else {
            panic!("expected service driver")
        };
        let snapshot: Document = mongodb::bson::deserialize_from_slice(&snapshot).unwrap();
        assert_eq!(
            snapshot.get_document("target").unwrap(),
            &doc! {"frontendRef":reference}
        );
        let links = snapshot.get_array("parents").unwrap();
        assert_eq!(links.len(), 1);
        let link = links[0].as_document().unwrap();
        assert_eq!(link.get_str("id").unwrap(), parent);
        assert!(link.get_binary_generic("key").is_ok());
    }
    tokens
        .update_one(
            doc! {"_id":&parent},
            doc! {"$set":{"frontendRef":{"notificationHandle":""}}},
        )
        .await
        .unwrap();
    assert!(Box::pin(claim()).await.is_err());
    tokens
        .update_one(
            doc! {"_id":&parent},
            doc! {"$set":{"frontendRef":{"notificationHandle":"notice"}}},
        )
        .await
        .unwrap();
    let valid_child = tokens.find_one(doc! {"_id":&child}).await.unwrap().unwrap();
    tokens
        .update_one(
            doc! {"_id":&child},
            doc! {"$set":{"parentTokenKey":"invalid"}},
        )
        .await
        .unwrap();
    assert!(Box::pin(claim()).await.is_err());
    tokens
        .replace_one(doc! {"_id":&child}, valid_child)
        .await
        .unwrap();
    assert!(matches!(
        Box::pin(claim()).await.unwrap(),
        Claim::NotificationHandle(_)
    ));
    tokens
        .update_one(doc! {"_id":&parent}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(Box::pin(claim()).await.is_err());
    repo.discard_powerbox_grant(lease, child_key).await.unwrap();
    assert_eq!(
        tokens.count_documents(doc! {"_id":&child}).await.unwrap(),
        0
    );
    // A direct claim carries the notification ID until the first durable save.
    tokens
        .insert_one(
            doc! {"_id":&child, "created":DateTime::now(), "owner":{"clientPowerboxRequest":{"sessionId":lease}},
            "frontendRef":{"notificationHandle":"notice"}},
        )
        .await
        .unwrap();
    let Claim::NotificationHandle(template) = Box::pin(claim()).await.unwrap() else {
        panic!("expected native direct handle");
    };
    assert_eq!(
        template,
        doc! {"frontendRef":{"notificationHandle":"notice"}, "requirements":[&requirement]}
    );
    repo.discard_powerbox_grant(lease, child_key).await.unwrap();
    // A directly issued Identity has no parent. Its durable copy still carries
    // the issuer's conditions, absolute expiration and the requester's condition.
    let issuer = doc! {"permissionsHeld":{"grainId":"owned","accountId":"alice"}};
    tokens
        .insert_one(
            doc! {"_id":&child,"created":DateTime::now(),"owner":{"clientPowerboxRequest":{"sessionId":lease}},
            "frontendRef":{"identity":"bob"},"expires":expires,"expiresIfUnused":expires,
            "requirements":[&issuer]},
        )
        .await
        .unwrap();
    let prepared = Box::pin(claim()).await.unwrap();
    let unused = doc! {"_id":&child,"expiresIfUnused":expires};
    assert!(tokens.find_one(unused.clone()).await.unwrap().is_some());
    Box::pin(repo.admit_powerbox_claim(lease, "owned", child_key, &requirement, &prepared))
        .await
        .unwrap();
    assert!(tokens.find_one(unused).await.unwrap().is_none());
    let Claim::Identity(grant) = prepared else {
        panic!("expected identity")
    };
    assert_eq!(
        grant.template,
        doc! {"frontendRef":{"identity":"bob"},"expires":expires,
        "requirements":[issuer,&requirement]}
    );
    repo.discard_powerbox_grant(lease, child_key).await.unwrap();
    // Conditions on any ancestor must still hold at exchange. A failed exchange
    // cannot consume the first-use deadline or leave a child behind.
    tokens
        .replace_one(
            doc! {"_id":&parent},
            doc! {"_id":&parent,"parentToken":&root,"expiresIfUnused":expires},
        )
        .await
        .unwrap();
    for fields in [
        doc! {"frontendRef":{"identity":"alice"},"requirements":[{"tokenValid":"missing"}]},
        doc! {"frontendRef":{"identity":"alice"},"requirements":[{"userIsAdmin":"missing"}]},
        doc! {"frontendRef":{"identity":"alice"},"revoked":true},
        doc! {"parentToken":&parent},
    ] {
        let mut ancestor = doc! {"_id":&root};
        ancestor.extend(fields);
        tokens
            .replace_one(doc! {"_id":&root}, ancestor)
            .await
            .unwrap();
        assert!(Box::pin(redeem()).await.is_err());
    }
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":&parent,"expiresIfUnused":expires})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        tokens.count_documents(doc! {"_id":&child}).await.unwrap(),
        0
    );
    let bytes = vec![1, 2, 3, 4];
    let app_ref = mongodb::bson::Binary {
        subtype: mongodb::bson::spec::BinarySubtype::Generic,
        bytes: bytes.clone(),
    };
    tokens
        .replace_one(
            doc! {"_id":&root},
            doc! {"_id":&root,"grainId":"owned","objectId":{"appRef":app_ref}},
        )
        .await
        .unwrap();
    Box::pin(redeem()).await.unwrap();
    assert!(
        Box::pin(repo.claim_powerbox("other", "owned", child_key, &doc! {}))
            .await
            .is_err()
    );
    assert!(
        Box::pin(repo.claim_powerbox(lease, "other", child_key, &doc! {}))
            .await
            .is_err()
    );
    let Claim::Supervisor {
        bytes: restored,
        provider: None,
        ..
    } = Box::pin(repo.claim_powerbox(lease, "owned", child_key, &doc! {}))
        .await
        .unwrap()
    else {
        panic!("expected local app object")
    };
    assert_eq!(restored, bytes);
    tokens
        .update_one(
            doc! {"_id":&root},
            doc! {"$set":{"grainId":"another-grain"}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.claim_powerbox(lease, "owned", child_key, &doc! {}))
            .await
            .is_err()
    );
    let users = repo.db.collection::<Document>("users");
    users
        .insert_one(doc! {"_id":"bob","expires":DateTime::now()})
        .await
        .unwrap();
    let grains = repo.db.collection::<Document>("grains");
    grains.insert_one(doc! {"_id":"another-grain","userId":"bob","appId":"app","packageId":"pkg","private":true}).await.unwrap();
    let Claim::Supervisor {
        provider: Some(provider),
        ..
    } = Box::pin(repo.claim_powerbox(lease, "owned", child_key, &doc! {}))
        .await
        .unwrap()
    else {
        panic!("expected remote supervisor")
    };
    assert_eq!(provider.grain, "another-grain");
    assert_eq!(provider.owner, "bob");
    assert_eq!(provider.command.argv, ["/app"]);
    users
        .update_one(
            doc! {"_id":"bob"},
            doc! {"$set":{"storageUsage":240_000_000}},
        )
        .await
        .unwrap();
    assert!(matches!(
        Box::pin(claim()).await,
        Err(Error::Invalid(
            "The owner is over the quota for running grains."
        ))
    ));
    users
        .update_one(
            doc! {"_id":"bob"},
            doc! {"$set":{"storageUsage":239_999_999}},
        )
        .await
        .unwrap();
    assert!(Box::pin(claim()).await.is_ok());
    users.delete_one(doc! {"_id":"bob"}).await.unwrap();

    grains
        .update_one(
            doc! {"_id":"another-grain"},
            doc! {"$set":{"trashed":DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.claim_powerbox(lease, "owned", child_key, &doc! {}))
            .await
            .is_err()
    );
    grains
        .delete_one(doc! {"_id":"another-grain"})
        .await
        .unwrap();
    tokens
        .update_one(
            doc! {"_id":&root},
            doc! {"$set":{"grainId":"owned","revoked":true}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.claim_powerbox(lease, "owned", child_key, &doc! {}))
            .await
            .is_err()
    );
    repo.discard_powerbox_grant(lease, child_key).await.unwrap();
    tokens
        .delete_many(doc! {"_id":{"$in":[parent,root]}})
        .await
        .unwrap();
}

async fn check_direct_view(repo: &Repository, login: &str, lease: &str) {
    let grains = repo.db.collection::<Document>("grains");
    grains
        .insert_one(
            doc! {"_id":"view-target","userId":"alice","title":"Target title",
            "cachedViewInfo":{"roles":[{},{"obsolete":true}]}},
        )
        .await
        .unwrap();
    let chain = [lease.to_owned()];
    let title = "Target title";
    let revision = Repository::powerbox_view_revision(
        &grains
            .find_one(doc! {"_id":"view-target"})
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let offer = |target: &str, title: &str| super::OfferedView {
        target: target.to_owned(),
        title: title.to_owned(),
        revision,
    };
    let shown = offer("view-target", title);
    let secret = "direct-view-test";
    let tokens = repo.db.collection::<Document>("apiTokens");
    let filter = doc! {"_id":token_hash(secret)};
    for (target, role) in [
        ("view-target", "1"),
        ("view-target", "00"),
        ("view-target", "none"),
        ("private", "all"),
        ("trash", "all"),
    ] {
        assert!(Box::pin(repo.issue_powerbox_view(
            login,
            &chain,
            &offer(target, title),
            role,
            secret
        ))
        .await
        .is_err());
    }
    assert!(Box::pin(repo.issue_powerbox_view(
        login,
        &["missing".into(), lease.into()],
        &shown,
        "all",
        secret,
    ))
    .await
    .is_err());
    assert_eq!(tokens.count_documents(filter.clone()).await.unwrap(), 0);
    let encoded = Box::pin(repo.issue_powerbox_view(login, &chain, &shown, "0", secret))
        .await
        .unwrap();
    use crate::sandstorm_capnp::{grain_capnp::ui_view, powerbox_capnp::powerbox_descriptor};
    use capnp::traits::HasTypeId;
    let message = crate::powerbox::descriptor::decode_descriptor(&encoded).unwrap();
    let tags = message
        .get_root::<powerbox_descriptor::Reader>()
        .unwrap()
        .get_tags()
        .unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags.get(0).get_id(), ui_view::Client::TYPE_ID);
    assert_eq!(
        tags.get(0)
            .get_value()
            .get_as::<ui_view::powerbox_tag::Reader>()
            .unwrap()
            .get_title()
            .unwrap()
            .to_str()
            .unwrap(),
        "Target title"
    );
    repo.discard_powerbox_grant("wrong-session", secret)
        .await
        .unwrap();
    let grant = tokens.find_one(filter.clone()).await.unwrap().unwrap();
    assert_eq!(grant.get_str("accountId").unwrap(), "alice");
    assert_eq!(grant.get_str("grainId").unwrap(), "view-target");
    assert_eq!(
        grant.get_document("roleAssignment").unwrap(),
        &doc! {"roleId":0i64}
    );
    assert_eq!(
        grant.get_document("owner").unwrap(),
        &doc! {"clientPowerboxRequest":{"grainId":"owned","sessionId":lease}}
    );
    repo.discard_powerbox_grant(lease, secret).await.unwrap();
    assert_eq!(tokens.count_documents(filter).await.unwrap(), 0);
    let choices = Box::pin(repo.powerbox_grains(
        login,
        &chain,
        &["EAZQAQEAABEBF1EEAQH_5-Jn6pjXtNsAAAA".into()],
    ))
    .await
    .unwrap();
    assert!(choices.cards.iter().any(|(id, _)| id == "view-target"));
    assert_eq!(
        choices.view_revisions.get("view-target"),
        Some(&(revision, title.to_owned()))
    );
    assert!(Box::pin(repo.issue_powerbox_view(
        login,
        &chain,
        &offer("view-target", "Previous title"),
        "0",
        secret,
    ))
    .await
    .is_err());
    grains
        .update_one(
            doc! {"_id":"view-target"},
            doc! {"$set":{"cachedViewInfo.roles.0.permissions":[true]}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.issue_powerbox_view(login, &chain, &shown, "0", secret,))
            .await
            .is_err()
    );
    assert_eq!(
        tokens
            .count_documents(doc! {"_id":token_hash(secret)})
            .await
            .unwrap(),
        0
    );
    grains
        .update_one(
            doc! {"_id":"view-target"},
            doc! {"$set":{"cachedViewInfo.roles.0.obsolete":true}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.issue_powerbox_view(login, &chain, &shown, "0", secret,))
            .await
            .is_err()
    );
    grains
        .update_one(
            doc! {"_id":"view-target"},
            doc! {"$set":{"userId":"bob","private":true}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(repo.issue_powerbox_view(login, &chain, &shown, "all", secret,))
            .await
            .is_err()
    );
    grains.delete_one(doc! {"_id":"view-target"}).await.unwrap();
}

async fn check_provider_leases(
    repo: &Repository,
    login: &str,
    origin: &str,
    parent: &crate::grain::View,
) {
    let descriptors = vec!["EAhQAQEAABEBF1EEAQH_y9-dR8kYld8AUAEBAXsAAA".to_owned()];
    let grains = repo.db.collection::<Document>("grains");
    let tag = crate::powerbox::descriptor::query_tags(&descriptors[0])
        .unwrap()
        .remove(0);
    let selected = doc! {"_id":{"$in":["owned","private","trash"]}};
    grains
        .update_many(
            selected.clone(),
            doc! {"$set":{"cachedViewInfo.matchRequests":[{"tags":[{"id":&tag.id}]}]}},
        )
        .await
        .unwrap();
    let matches = repo
        .powerbox_grains(login, std::slice::from_ref(&parent.lease), &descriptors)
        .await
        .unwrap();
    assert!(!matches.payment_source && !matches.payment_acceptor);
    assert_eq!(matches.cards.len(), 1);
    assert_eq!(matches.cards[0].0, "owned");
    assert!(matches.cards[0].1.hosted_object);
    grains
        .update_many(
            selected,
            doc! {"$unset":{"cachedViewInfo.matchRequests":""}},
        )
        .await
        .unwrap();
    let provider_query = vec![
        "EAZQAQEAABEBF1EEAQH_5-Jn6pjXtNsAAAA".to_owned(),
        descriptors[0].clone(),
    ];
    let open = |requester, grain| {
        repo.issue_provider_session(login, grain, origin, requester, &provider_query)
    };
    let root = std::slice::from_ref(&parent.lease);
    let unknown = ["rr-unknown".to_owned()];
    assert!(open(&unknown, "owned").await.is_err());
    assert!(open(root, "trash").await.is_err());
    assert!(
        open(root, "owned").await.is_err(),
        "a withdrawn advertisement must not open a provider"
    );
    grains
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$set":{"cachedViewInfo.matchRequests":[{"tags":[{"id":&tag.id}]}]}},
        )
        .await
        .unwrap();
    let provider = open(root, "owned").await.unwrap();
    let launch = repo
        .app_launch(&provider.lease, &provider.origin)
        .await
        .unwrap();
    let request = launch.request.unwrap();
    assert_eq!(request.requesting_session, parent.lease);
    assert_eq!(request.descriptors, descriptors);
    let sessions = repo.db.collection::<Document>("sessions");
    let tokens = repo.db.collection::<Document>("apiTokens");
    let chain = [parent.lease.clone(), provider.lease.clone()];
    let denied_chain = [unknown[0].clone(), provider.lease.clone()];
    assert!(open(&denied_chain, "owned").await.is_err());
    let nested = open(&chain, "owned").await.unwrap();
    assert!(repo
        .poll_provider(login, root, &nested.lease)
        .await
        .is_err());
    sessions
        .update_one(
            doc! {"_id":&provider.lease},
            doc! {"$set":{"rustShellLeaseExpires":DateTime::now().timestamp_millis()+20000}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.poll_provider(login, &chain, &nested.lease)
            .await
            .unwrap(),
        None
    );
    let row = sessions
        .find_one(doc! {"_id":&provider.lease})
        .await
        .unwrap()
        .unwrap();
    assert!(
        row.get_i64("rustShellLeaseExpires").unwrap() > DateTime::now().timestamp_millis() + 30000
    );

    // Renew up to the remaining login lifetime once. Further waiting polls
    // cannot extend that deadline and must leave the write revision alone.
    let links = repo.db.collection::<Document>("rustShellLinkedSessions");
    let link = doc! {"_id":hash(login)};
    let expires = DateTime::now().timestamp_millis() + 25_000;
    let original = links
        .find_one_and_update(link.clone(), doc! {"$set":{"expires":expires}})
        .await
        .unwrap()
        .unwrap();
    sessions
        .update_one(
            doc! {"_id":&nested.lease},
            doc! {"$set":{"rustShellLeaseExpires":expires-5_000}},
        )
        .await
        .unwrap();
    assert_eq!(
        repo.poll_provider(login, &chain, &nested.lease)
            .await
            .unwrap(),
        None
    );
    let renewed = links.find_one(link.clone()).await.unwrap().unwrap();
    assert_ne!(renewed.get("writeRevision"), original.get("writeRevision"));
    for _ in 0..2 {
        assert_eq!(
            repo.poll_provider(login, &chain, &nested.lease)
                .await
                .unwrap(),
            None
        );
    }
    let unchanged = links
        .find_one_and_update(
            link,
            doc! {"$set":{"expires":original.get("expires").unwrap()}},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.get("writeRevision"), renewed.get("writeRevision"));

    let next_check = std::cell::Cell::new(0);
    let mut waiting = Box::pin(repo.wait_provider(login, root, &provider.lease, &next_check));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut waiting)
            .await
            .is_err()
    );
    for (id, requester, token) in [
        (&nested.lease, &provider.lease, "cancel-result"),
        (&provider.lease, &parent.lease, "deliver-result"),
    ] {
        tokens.insert_one(doc! {"_id":super::token_hash(token),"created":DateTime::now(),"owner":{"clientPowerboxOffer":{"sessionId":"stage"}}}).await.unwrap();
        repo.publish_powerbox(
            id,
            "stage",
            token,
            doc! {},
            PowerboxDelivery::Fulfill {
                requester,
                descriptor: "descriptor".into(),
            },
        )
        .await
        .unwrap();
        assert!(repo
            .db
            .collection::<Document>("rustShellPendingPowerboxResults")
            .find_one(doc! {"_id":super::token_hash(token)})
            .await
            .unwrap()
            .is_some());
    }
    repo.close_provider(&parent.lease, &nested.lease)
        .await
        .unwrap();
    assert!(sessions
        .find_one(doc! {"_id":&nested.lease})
        .await
        .unwrap()
        .is_some());
    let (a, b) = tokio::join!(
        waiting,
        Box::pin(repo.poll_provider(login, root, &provider.lease))
    );
    let expected = Some(("deliver-result".to_owned(), "descriptor".to_owned()));
    assert_eq!(a.unwrap(), expected);
    assert_eq!(b.unwrap(), expected);
    assert!(
        Box::pin(repo.acknowledge_provider(login, root, &provider.lease, "wrong-result"))
            .await
            .is_err()
    );
    for lease in [&parent.lease, &provider.lease] {
        let before = sessions
            .find_one_and_update(
                doc! {"_id":lease},
                doc! {"$set":{"rustNativeExpiresAt":DateTime::now()}},
            )
            .await
            .unwrap()
            .unwrap();
        assert!(Box::pin(repo.poll_provider(login, root, &provider.lease))
            .await
            .is_err());
        assert!(Box::pin(repo.acknowledge_provider(
            login,
            root,
            &provider.lease,
            "deliver-result"
        ))
        .await
        .is_err());
        sessions.update_one(doc! {"_id":lease},
            doc! {"$set":{"rustNativeExpiresAt":*before.get_datetime("rustNativeExpiresAt").unwrap()}})
            .await.unwrap();
    }
    assert!(repo
        .db
        .collection::<Document>("rustShellPendingPowerboxResults")
        .find_one(doc! {"_id":super::token_hash("deliver-result")})
        .await
        .unwrap()
        .is_some());
    for _ in 0..2 {
        Box::pin(repo.acknowledge_provider(login, root, &provider.lease, "deliver-result"))
            .await
            .unwrap();
    }
    assert!(tokens
        .find_one(doc! {"_id":super::token_hash("cancel-result")})
        .await
        .unwrap()
        .is_none());
    for token in ["cancel-result", "deliver-result"] {
        assert!(repo
            .db
            .collection::<Document>("rustShellPendingPowerboxResults")
            .find_one(doc! {"_id":super::token_hash(token)})
            .await
            .unwrap()
            .is_none());
        repo.reconcile_powerbox_result(&super::token_hash(token))
            .await
            .unwrap();
    }
    repo.close_provider(&parent.lease, &provider.lease)
        .await
        .unwrap();
    assert_eq!(
        tokens
            .delete_one(doc! {"_id":super::token_hash("deliver-result")})
            .await
            .unwrap()
            .deleted_count,
        1
    );
    grains
        .update_one(
            doc! {"_id":"owned"},
            doc! {"$unset":{"cachedViewInfo.matchRequests":""}},
        )
        .await
        .unwrap();
}

async fn check_powerbox_publication(repo: &Repository, session: &str, launch: &AppLaunch) {
    let tokens = repo.db.collection::<Document>("apiTokens");
    let sessions = repo.db.collection::<Document>("sessions");
    let owner = doc! {"clientPowerboxOffer":{"sessionId":"staged"}};
    let grant = launch.powerbox_requirement(&[true]);
    let first = token_hash("first view");
    for raw in ["first view", "duplicate view", "object"] {
        let mut token = doc! {"_id":token_hash(raw),"created":DateTime::now(),"grainId":"owned","accountId":"alice","owner":&owner};
        if raw == "object" {
            token.insert("objectId", doc! {"appRef":"object"});
        }
        tokens.insert_one(token).await.unwrap();
    }
    let stale = token_hash("stale");
    tokens
        .insert_one(doc! {"_id":&stale,"created":DateTime::from_millis(0),
        "grainId":"owned","accountId":"alice","owner":&owner})
        .await
        .unwrap();
    assert!(repo
        .publish_powerbox(
            session,
            "staged",
            "stale",
            grant.clone(),
            PowerboxDelivery::SaveView("Expired")
        )
        .await
        .is_err());
    assert_eq!(
        tokens
            .find_one(doc! {"_id":&stale})
            .await
            .unwrap()
            .unwrap()
            .get_document("owner")
            .unwrap(),
        &owner
    );
    tokens.delete_one(doc! {"_id":&stale}).await.unwrap();
    for raw in ["first view", "duplicate view"] {
        repo.publish_powerbox(
            session,
            "staged",
            raw,
            grant.clone(),
            PowerboxDelivery::SaveView("Offered title"),
        )
        .await
        .unwrap();
        let row = sessions
            .find_one(doc! {"_id":session})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            presentation::string(&row, "powerboxView.offer.uiView.tokenId"),
            first
        );
    }
    assert!(tokens
        .find_one(doc! {"_id":token_hash("duplicate view")})
        .await
        .unwrap()
        .is_none());
    let view = tokens.find_one(doc! {"_id":&first}).await.unwrap().unwrap();
    assert_eq!(
        presentation::string(&view, "owner.user.title"),
        "Offered title"
    );
    assert_eq!(presentation::string(&view, "owner.user.accountId"), "alice");
    assert!(presentation::at(&view, "owner.user.denormalizedGrainMetadata").is_some());
    assert_eq!(
        view.get_array("requirements").unwrap(),
        &[Bson::Document(grant.clone())]
    );
    assert!(repo
        .publish_powerbox(
            session,
            "staged",
            "object",
            grant.clone(),
            PowerboxDelivery::SaveView("Invalid")
        )
        .await
        .is_err());

    // A closed provider cannot leave either a transferred token or a result.
    sessions
        .update_one(
            doc! {"_id":session},
            doc! {"$set":{"rustPowerboxClosing":true,"powerboxRequest.requestingSession":"parent"}},
        )
        .await
        .unwrap();
    let fulfill = || PowerboxDelivery::Fulfill {
        requester: "parent",
        descriptor: "packed".into(),
    };
    assert!(repo
        .publish_powerbox(session, "staged", "object", grant.clone(), fulfill())
        .await
        .is_err());
    let object = tokens
        .find_one(doc! {"_id":token_hash("object")})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(object.get_document("owner").unwrap(), &owner);
    assert!(!object.contains_key("requirements"));
    sessions
        .update_one(
            doc! {"_id":session},
            doc! {"$unset":{"rustPowerboxClosing":""}},
        )
        .await
        .unwrap();
    repo.publish_powerbox(session, "staged", "object", grant, fulfill())
        .await
        .unwrap();
    let object = tokens
        .find_one(doc! {"_id":token_hash("object")})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        presentation::string(&object, "owner.clientPowerboxRequest.sessionId"),
        "parent"
    );
    sessions
        .update_one(
            doc! {"_id":session},
            doc! {"$unset":{"powerboxRequest":"","powerboxView":""}},
        )
        .await
        .unwrap();
    tokens
        .delete_many(doc! {"_id":{"$in":[first,token_hash("object")]}})
        .await
        .unwrap();
}
