use super::*;
use crate::repository::{test_replica::fixture, ProviderIdentity};

async fn stage(repo: &Repository, binding: &str, name: &str) -> String {
    let config = repo.saml_config().await.unwrap();
    let start = repo
        .start_saml(binding, "https://example.org")
        .await
        .unwrap();
    let row = doc! {"session":{"provider":config.fingerprint(),"issuer":"idp","subject":name,
    "nameId":name,"sessionIndexes":["idp-session"]},"email":"test@example.org"};
    let id = format!("_rust_{}", hash(&start.request));
    repo.saml_attempts()
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"stagedIdentity":row,"receipt":hash("receipt")}},
        )
        .await
        .unwrap();
    repo.confirm_saml(&id, "receipt", &[binding.into()])
        .await
        .unwrap();
    start.request
}

#[tokio::test]
#[ignore = "requires bundled mongod7"]
async fn saml_publication_rolls_back_for_login_and_link() {
    let (_dir, _mongo, repo) = fixture().await;
    let settings = repo.db.collection::<Document>("settings");
    settings
        .insert_many([
            doc! {"_id":"saml","value":true},
            doc! {"_id":"samlEntryPoint","value":"https://idp.test/login"},
            doc! {"_id":"samlPublicCert","value":"original-cert"},
        ])
        .await
        .unwrap();
    let start = repo
        .start_saml("login", "https://example.org")
        .await
        .unwrap();
    repo.db.run_command(doc! {"profile":2}).await.unwrap();
    assert!(repo
        .finish_saml("login", &start.request)
        .await
        .unwrap()
        .is_none());
    repo.db.run_command(doc! {"profile":0}).await.unwrap();
    let profile = repo.db.collection::<Document>("system.profile");
    for (collection, reads) in [("settings", 0), ("rustShellSamlAttempts", 1)] {
        assert_eq!(profile.count_documents(doc!{"ns":format!("fixture.{collection}"),"op":{"$in":["query","command","update","remove"]}}).await.unwrap(),reads);
    }
    let key = stage(&repo, "login", "subject-a").await;
    let confirmed = repo.finish_saml("login", &key).await.unwrap().unwrap();
    let users = repo.db.collection::<Document>("users");
    users
        .insert_one(
            doc! {"_id":"legacy","type":"credential","services":{"saml":{"id":"subject-a"}}},
        )
        .await
        .unwrap();
    assert!(repo.login_with_saml(&confirmed, None).await.is_err());
    users.delete_one(doc! {"_id":"legacy"}).await.unwrap();
    let login = repo.login_with_saml(&confirmed, None).await.unwrap();
    assert!(repo.login_with_saml(&confirmed, None).await.is_err());
    let binding = format!("link:{}", login.token);
    let key = stage(&repo, &binding, "subject-b").await;
    let confirmed = repo.finish_saml(&binding, &key).await.unwrap().unwrap();
    settings
        .update_one(
            doc! {"_id":"samlPublicCert"},
            doc! {"$set":{"value":"rotated-cert"}},
        )
        .await
        .unwrap();
    assert!(repo
        .link_provider_credential(&login.token, ProviderIdentity::Saml(&confirmed))
        .await
        .is_err());
    assert!(repo.finish_saml(&binding, &key).await.unwrap().is_some());
    settings
        .update_one(
            doc! {"_id":"samlPublicCert"},
            doc! {"$set":{"value":"original-cert"}},
        )
        .await
        .unwrap();
    let id = hash("saml:scoped\0subject-b");
    // Fail after consuming the attempt, during credential linking.
    users.insert_one(doc! {"_id":&id,"type":"credential","profile":{"name":"B"},"services":{"saml":{"id":"scoped\0subject-b"}},"suspended":{"admin":"admin"}}).await.unwrap();
    assert!(repo
        .link_provider_credential(&login.token, ProviderIdentity::Saml(&confirmed))
        .await
        .is_err());
    users
        .update_one(doc! {"_id":id}, doc! {"$unset":{"suspended":""}})
        .await
        .unwrap();
    repo.link_provider_credential(&login.token, ProviderIdentity::Saml(&confirmed))
        .await
        .unwrap();
    assert!(repo.finish_saml(&binding, &key).await.is_err());
}
