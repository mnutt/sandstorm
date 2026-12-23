use super::tests::{assert_session, seed_saml_link};
use super::*;
use crate::repository::test_replica::fixture;
use std::{path::Path, process::Command};

fn pair(filename: &str) -> (String, String) {
    let key = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(filename);
    let cert = Command::new("openssl")
        .args([
            "req",
            "-new",
            "-x509",
            "-days",
            "1",
            "-subj",
            "/CN=SAML test",
            "-key",
        ])
        .arg(&key)
        .output()
        .unwrap();
    assert!(cert.status.success());
    (
        std::fs::read_to_string(key).unwrap(),
        String::from_utf8(cert.stdout).unwrap(),
    )
}

#[tokio::test]
#[ignore = "requires bundled mongod7 and openssl"]
async fn saml_metadata_rotation_and_logout_commit_use_working_signer() {
    let (_dir, _mongo, repo) = fixture().await;
    let origin = repo.primary_origin();
    let dual = "https://rust.example.org";
    let (key1, cert1) = pair("oidc-test-key.pem");
    let (key2, cert2) = pair("oidc-other-test-key.pem");
    let dest = format!("{origin}/auth/saml/logout");
    let keys = repo.db.collection::<Document>("rustShellSamlKeys");
    repo.db
        .collection::<Document>("settings")
        .insert_many([
            doc! {"_id":"saml","value":true},
            doc! {"_id":"samlPublicCert","value":&cert1},
            doc! {"_id":"samlEntryPoint","value":"https://idp.test/login"},
            doc! {"_id":"samlLogout","value":"https://idp.test/logout"},
        ])
        .await
        .unwrap();
    let scalar = |s: &str| {
        s.lines()
            .filter(|s| !s.starts_with("-----"))
            .collect::<String>()
    };
    let now = DateTime::now().try_to_rfc3339_string().unwrap();
    let xml = format!(
        r#"<p:LogoutRequest xmlns:p="{PROTOCOL}" xmlns:s="{ASSERTION}" Version="2.0" ID="receipt" IssueInstant="{now}" Destination="{dest}"><s:Issuer>idp</s:Issuer><s:NameID>demo</s:NameID></p:LogoutRequest>"#
    );
    let idp = Signer::from_pem(&key1, &cert1).unwrap();
    let url = idp
        .sign_redirect(Url::parse(&dest).unwrap(), "SAMLRequest", &xml, None)
        .unwrap();
    let query = Url::parse(&url).unwrap().query().unwrap().to_owned();
    let session = verified_request(query.clone(), cert1.clone(), dest.clone()).unwrap();
    seed_saml_link(&repo, "cookie", &session.subject, &[]).await;
    keys.insert_one(doc! {"_id":"signing","privateKey":&key1,"certificate":&cert2})
        .await
        .unwrap();
    let metadata = repo.saml_metadata(&origin).await.unwrap();
    assert!(!metadata.contains("SingleLogoutService"));
    assert!(!metadata.contains("/_saml/validate"));
    assert!(metadata.contains(&format!(
        r#"Location="{origin}/auth/saml/callback" index="2" isDefault="true""#
    )));
    assert!(repo
        .provider_saml_logout(query.clone(), &origin)
        .await
        .is_err());
    assert_session(&repo, "cookie", true).await;
    for (key, cert) in [(&key1, &cert1), (&key2, &cert2)] {
        keys.update_one(
            doc! {"_id":"signing"},
            doc! {"$set":{"privateKey":key,"certificate":cert}},
        )
        .await
        .unwrap();
        let metadata = repo.saml_metadata(&origin).await.unwrap();
        assert!(metadata.contains(&scalar(cert)) && metadata.contains(&dest));
        assert!(!metadata.contains("PRIVATE KEY"));
        let metadata = repo.saml_metadata(dual).await.unwrap();
        assert!(metadata.contains(r#"/_saml/validate/default" index="1" isDefault="true""#));
        assert!(metadata.contains(&format!("{dual}/auth/saml/callback")));
    }
    let mut tx = repo.db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    assert!(repo
        .lock_signer_revision(&mut tx, idp.revision)
        .await
        .is_err());
    tx.abort_transaction().await.unwrap();
    assert_session(&repo, "cookie", true).await;
    let url = repo.provider_saml_logout(query, &origin).await.unwrap();
    let (xml, _) = verified_xml(
        Url::parse(&url).unwrap().query().unwrap().into(),
        &cert2,
        Message::Response,
    )
    .unwrap();
    assert!(xml.contains(r#"InResponseTo="receipt""#));
    assert_session(&repo, "cookie", false).await;
}
