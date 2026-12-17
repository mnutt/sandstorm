//! Uses a separate database on the enclosing test's disposable replica set.
use crate::{
    admin_appsnet::Change,
    repository::{
        new_sturdy_ref, token_hash, Claim, Error, NetworkChoice, Repository, SavedDriver,
    },
    sandstorm_capnp::supervisor_capnp::api_token_owner,
    shell_capnp::admin_resources::Kind,
};
use mongodb::bson::{doc, Document};

const EDITOR: &str = "h37dm17aa89yrd8zuqpdn36p6zntumtv08fjpu8a8zrte7q1cn60"; // Etherpad
const PACKAGE: &str = "000000000000000000000000000000a1";
const DOWNLOAD: &str = "000000000000000000000000000000a2";

pub(super) async fn exercise(port: u16) {
    let repo = Repository::connect(
        &format!("mongodb://127.0.0.1:{port}/admin_resources?replicaSet=test"),
        "https://example.test",
        "*.example.test",
        false,
        false,
    )
    .await
    .unwrap();
    repo.initialize_schema(false, false).await.unwrap();
    let admin = repo
        .login_with_dev_account("Alice", true, None)
        .await
        .unwrap()
        .token;
    let member = Box::pin(check_preinstalls(&repo, &admin)).await;
    Box::pin(check_network(&repo, &admin, &member)).await;
}

fn select(id: &str, package: &str) -> Change {
    Change {
        id: id.to_owned(),
        package: package.to_owned(),
        expected: None,
        select: true,
    }
}

async fn check_preinstalls(repo: &Repository, admin: &str) -> String {
    let col = |name| repo.db.collection::<Document>(name);
    let defaults = repo.resource_apps(admin).await.unwrap();
    assert_eq!(defaults.len(), 5);
    assert!(defaults
        .iter()
        .all(|app| app.selected.as_deref() == Some("") && app.status == "notReady"));
    assert_eq!(
        defaults.iter().find(|app| app.id == EDITOR).unwrap().suite,
        "Productivity suite"
    );
    let original = repo
        .find("settings", doc! {"_id":"preinstalledApps"})
        .await
        .unwrap()
        .unwrap();
    col("settings")
        .update_one(
            doc! {"_id":"appIndexUrl"},
            doc! {"$set":{"value":"https://catalog.invalid"}},
        )
        .await
        .unwrap();
    let configure_editor = |package| Change {
        expected: Some(String::new()),
        ..select(EDITOR, package)
    };
    col("appIndex")
        .insert_many([
            doc! {"_id":EDITOR,"name":"Editor","packageId":PACKAGE,"versionNumber":1},
            doc! {"_id":"queued","name":"Queued app","packageId":DOWNLOAD,"versionNumber":2},
        ])
        .await
        .unwrap();
    col("packages").insert_one(doc!{"_id":PACKAGE,"appId":EDITOR,"status":"ready","shouldCleanup":true,
        "manifest":{"appVersion":1,"appTitle":{"defaultText":"Editor"},"actions":[{"input":{"none":null},"title":{"defaultText":"New document"}}]}}).await.unwrap();

    // An invalid second edit must roll back the first edit, including its installer job.
    assert!(matches!(
        repo.change_resource_apps(
            admin,
            &[select("queued", DOWNLOAD), configure_editor(DOWNLOAD)]
        )
        .await,
        Err(Error::Invalid(_))
    ));
    assert!(repo.package_jobs().await.unwrap().is_empty());
    repo.change_resource_apps(
        admin,
        &[configure_editor(PACKAGE), select("queued", DOWNLOAD)],
    )
    .await
    .unwrap();
    let jobs = repo.package_jobs().await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, DOWNLOAD);
    assert_eq!(
        jobs[0].url,
        format!("https://catalog.invalid/packages/{DOWNLOAD}")
    );
    let apps = repo.resource_apps(admin).await.unwrap();
    let editor = apps.iter().find(|a| a.id == EDITOR).unwrap();
    assert_eq!(editor.selected.as_deref(), Some(PACKAGE));
    assert_eq!(editor.status, "ready");
    assert_eq!(
        apps.iter().find(|a| a.id == "queued").unwrap().status,
        "download"
    );
    let settings = repo
        .find("settings", doc! {"_id":"preinstalledApps"})
        .await
        .unwrap()
        .unwrap();
    for previous in original.get_array("value").unwrap() {
        if previous.as_document().unwrap().get_str("appId").unwrap() != EDITOR {
            assert!(settings.get_array("value").unwrap().contains(previous));
        }
    }

    let member = repo
        .login_with_dev_account("Bob", true, None)
        .await
        .unwrap()
        .token;
    let bob = repo.authorize(&member).await.unwrap().account_id;
    let actions = col("userActions");
    assert_eq!(
        actions.count_documents(doc! {"userId":&bob}).await.unwrap(),
        1
    );
    assert!(actions
        .find_one(doc! {"userId":&bob,"packageId":PACKAGE,"appId":EDITOR})
        .await
        .unwrap()
        .is_some());
    let remove = || Change {
        expected: Some(PACKAGE.to_owned()),
        select: false,
        ..select(EDITOR, PACKAGE)
    };
    assert!(matches!(
        repo.resource_apps(&member).await,
        Err(Error::AdminRequired)
    ));
    assert_eq!(
        repo.change_resource_apps(&member, &[remove()]).await,
        Err(Error::AdminRequired)
    );
    assert!(matches!(
        repo.change_resource_apps(admin, &[select(EDITOR, PACKAGE)])
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        repo.find("settings", doc! {"_id":"preinstalledApps"})
            .await
            .unwrap(),
        Some(settings)
    );

    repo.change_resource_apps(admin, &[remove()]).await.unwrap();
    let carol = repo
        .login_with_dev_account("Carol", true, None)
        .await
        .unwrap();
    let carol = repo.authorize(&carol.token).await.unwrap().account_id;
    assert_eq!(
        actions
            .count_documents(doc! {"userId":carol})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        actions
            .count_documents(doc! {"userId":bob,"packageId":PACKAGE})
            .await
            .unwrap(),
        1
    );
    member
}

async fn check_network(repo: &Repository, admin: &str, member: &str) {
    let admin_id = repo.admin_id(admin).await.unwrap();
    let bob = repo.authorize(member).await.unwrap().account_id;
    let col = |name| repo.db.collection::<Document>(name);
    col("plans")
        .insert_one(doc! {"_id":"free","grains":100,"storage":1_000_000})
        .await
        .unwrap();
    col("grains").insert_one(doc!{"_id":"requester","userId":&bob,"appId":EDITOR,"packageId":PACKAGE,"title":"Test grain","identityId":"ab".repeat(32)}).await.unwrap();
    let session = repo
        .issue_account_session(member, "requester", "https://example.test")
        .await
        .unwrap();
    let chain = [session.lease.clone()];
    let tokens = col("apiTokens");
    assert!(matches!(
        repo.resource_grants_page(member, "").await,
        Err(Error::AdminRequired)
    ));
    assert_eq!(
        repo.create_network_grant(member, Kind::Tls).await,
        Err(Error::AdminRequired)
    );
    assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 0);
    tokens
        .insert_one(doc! {"_id":"unrelated","frontendRef":{"identity":&bob}})
        .await
        .unwrap();
    assert!(matches!(
        repo.revoke_network_grant(admin, "unrelated").await,
        Err(Error::Invalid(_))
    ));
    assert!(!repo
        .find("apiTokens", doc! {"_id":"unrelated"})
        .await
        .unwrap()
        .unwrap()
        .contains_key("revoked"));

    for (kind, expected) in [
        (Kind::Outbound, NetworkChoice::Plain),
        (Kind::Tls, NetworkChoice::Tls),
        (Kind::Inbound, NetworkChoice::Interface),
    ] {
        let link = repo.create_network_grant(admin, kind).await.unwrap();
        let source = link.strip_prefix("https://api.example.test/#").unwrap();
        let hash = token_hash(source);
        let (grants, _) = repo.resource_grants_page(admin, "").await.unwrap();
        let root = grants.iter().find(|g| g.id == hash).unwrap();
        assert!(!root.revoked);
        assert_eq!(root.kind, kind);
        assert_eq!(root.introducer_id, admin_id);
        assert_eq!(
            repo.revoke_network_grant(member, &hash).await,
            Err(Error::AdminRequired)
        );
        let child = new_sturdy_ref().unwrap();
        Box::pin(repo.seed_powerbox_grant(member, &chain, source, &child))
            .await
            .unwrap();
        let requirement =
            doc! {"permissionsHeld":{"grainId":"requester","accountId":&bob,"permissions":[]}};
        let Claim::Network { kind, template } =
            Box::pin(repo.claim_powerbox(&session.lease, "requester", &child, &requirement))
                .await
                .unwrap()
        else {
            panic!("expected a network capability")
        };
        assert_eq!(kind, expected);
        let mut msg = capnp::message::Builder::new_default();
        let mut owner = msg.init_root::<api_token_owner::Builder>();
        owner.reborrow().init_grain().set_grain_id("requester");
        let saved = Box::pin(repo.save_powerbox_grant(template, owner.into_reader()))
            .await
            .unwrap();
        assert!(matches!(
            Box::pin(repo.restore_driver("different-grain", &saved)).await,
            Err(Error::Forbidden)
        ));
        let SavedDriver::Network(mode, live) = Box::pin(repo.restore_driver("requester", &saved))
            .await
            .unwrap()
        else {
            panic!("expected restored network driver")
        };
        assert_eq!(mode, expected);
        repo.network_deadline(&live).await.unwrap();

        col("users")
            .update_one(doc! {"_id":&admin_id}, doc! {"$set":{"isAdmin":false}})
            .await
            .unwrap();
        assert!(matches!(
            Box::pin(repo.restore_driver("requester", &saved)).await,
            Err(Error::SharedLinkUnavailable)
        ));
        assert_eq!(
            repo.revoke_network_grant(admin, &hash).await,
            Err(Error::AdminRequired)
        );
        col("users")
            .update_one(doc! {"_id":&admin_id}, doc! {"$set":{"isAdmin":true}})
            .await
            .unwrap();
        Box::pin(repo.restore_driver("requester", &saved))
            .await
            .unwrap();
        tokens
            .update_one(doc! {"_id":&hash}, doc! {"$set":{"hasApiHost":true}})
            .await
            .unwrap();
        col("apiHosts")
            .insert_one(doc! {"_id":&hash,"hash2":token_hash(&hash)})
            .await
            .unwrap();
        repo.revoke_network_grant(admin, &hash).await.unwrap();
        assert!(repo
            .resource_grants_page(admin, "")
            .await
            .unwrap()
            .0
            .iter()
            .any(|g| g.id == hash && g.revoked));
        assert!(repo
            .find("apiHosts", doc! {"_id":&hash,"revoked":true})
            .await
            .unwrap()
            .is_some());
        assert!(matches!(
            Box::pin(repo.restore_driver("requester", &saved)).await,
            Err(Error::SharedLinkUnavailable)
        ));
        assert_eq!(
            repo.network_deadline(&live).await,
            Err(Error::SharedLinkUnavailable)
        );
        let denied_child = new_sturdy_ref().unwrap();
        assert_eq!(
            Box::pin(repo.seed_powerbox_grant(member, &chain, source, &denied_child)).await,
            Err(Error::SharedLinkUnavailable)
        );
        assert!(repo
            .find("apiTokens", doc! {"_id":token_hash(&denied_child)})
            .await
            .unwrap()
            .is_none());
    }
}
