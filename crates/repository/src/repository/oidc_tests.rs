//! Signed local provider fixtures; never contacts an external identity provider.
use super::*;
use crate::oauth::{Completion, Provider, Service, Verified};
use axum::{
    extract::Form,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use mongodb::bson::{doc, DateTime, Document};
use openidconnect::{
    core::{CoreIdToken, CoreIdTokenClaims, CoreJwsSigningAlgorithm, CoreRsaPrivateSigningKey},
    AccessToken, JsonWebKeyId, PrivateSigningKey,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

#[derive(Default)]
struct Control {
    mode: String,
    method: String,
    nonce: String,
    challenge: String,
    rotated: bool,
}
pub(super) async fn exercise(repo: &Repository, session: &crate::session::Session) {
    let settings = repo.db.collection::<Document>("settings");
    let configs = repo
        .db
        .collection::<Document>("meteor_accounts_loginServiceConfiguration");
    let saved_setting = settings.find_one(doc! {"_id":"oidc"}).await.unwrap();
    let saved_config = configs.find_one(doc! {"service":"oidc"}).await.unwrap();
    settings
        .replace_one(doc! {"_id":"oidc"}, doc! {"_id":"oidc","value":true})
        .upsert(true)
        .await
        .unwrap();
    let key = Arc::new(
        CoreRsaPrivateSigningKey::from_pem(
            include_str!("../../../server/tests/fixtures/oidc-test-key.pem"),
            Some(JsonWebKeyId::new("first".into())),
        )
        .unwrap(),
    );
    let other = Arc::new(
        CoreRsaPrivateSigningKey::from_pem(
            include_str!("../../../server/tests/fixtures/oidc-other-test-key.pem"),
            Some(JsonWebKeyId::new("second".into())),
        )
        .unwrap(),
    );
    let control = Arc::new(Mutex::new(Control::default()));
    let calls = Arc::new(AtomicUsize::new(0));
    let redirects = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let token_control = control.clone();
    let token_calls = calls.clone();
    let issuer = base.clone();
    let token_key = key.clone();
    let token_other = other.clone();
    let key_control = control.clone();
    let key_first = key.clone();
    let key_second = other.clone();
    let info_control = control.clone();
    let redirect_calls = redirects.clone();
    let router=Router::new().route("/keys",get(move || {let control=key_control.clone();let first=key_first.clone();let second=key_second.clone();async move {
        let control=control.lock().unwrap();
        if control.mode=="keys-redirect" {return Redirect::temporary("/forbidden").into_response();}
        let key=if control.rotated {second} else {first};
        Json(serde_json::json!({"keys":[key.as_verification_key()]})).into_response()
    }})).route("/token",post(move |headers:HeaderMap,Form(form):Form<HashMap<String,String>>| {
        let state=token_control.clone();let calls=token_calls.clone();let issuer=issuer.clone();let first=token_key.clone();let second=token_other.clone();async move {
            calls.fetch_add(1,Ordering::SeqCst);
            let state=state.lock().unwrap();
            assert_eq!(form["grant_type"],"authorization_code");assert_eq!(form["code"],"proof");
            assert_eq!(form["redirect_uri"],"https://main.test/_oauth/oidc");
            assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),state.challenge);
            match state.method.as_str() {
                "client_secret_basic"=>{assert_eq!(headers["authorization"],format!("Basic {}",STANDARD.encode("test-client:test-secret")));assert!(!form.contains_key("client_secret"));},
                "client_secret_post"=>{assert!(!headers.contains_key("authorization"));assert_eq!(form["client_id"],"test-client");assert_eq!(form["client_secret"],"test-secret");},
                "none"=>{assert!(!headers.contains_key("authorization"));assert_eq!(form["client_id"],"test-client");assert!(!form.contains_key("client_secret"));},
                _=>panic!("unexpected authentication"),
            }
            if state.mode=="token-redirect" {return Redirect::temporary("/forbidden").into_response();}
            let now=DateTime::now().timestamp_millis()/1000;
            let mut claims=serde_json::json!({"iss":issuer,"sub":"subject1","aud":"test-client","exp":now+600,"iat":now,"nonce":state.nonce});
            match state.mode.as_str() {
                "issuer"=>claims["iss"]="https://other.example.test".into(),
                "audience"=>claims["aud"]="other-client".into(),
                "nonce"=>claims["nonce"]="other-nonce".into(),
                "expired"=>claims["exp"]=(now-10).into(),
                "azp"=>claims["azp"]="other-client".into(),
                "missing-azp"=>claims["aud"]=serde_json::json!(["test-client","other-client"]),
                "multi-audience"=>{claims["aud"]=serde_json::json!(["test-client","other-client"]);claims["azp"]="test-client".into();},
                _=>{},
            }
            let claims:CoreIdTokenClaims=serde_json::from_value(claims).unwrap();
            let key=if state.rotated || state.mode=="signature" {second} else {first};
            let token=CoreIdToken::new(claims,&*key,CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,Some(&AccessToken::new(if state.mode=="hash" {"wrong"} else {"access"}.into())),None).unwrap();
            let mut response=serde_json::json!({"access_token":"access","refresh_token":"refresh","token_type":"Bearer","expires_in":600,"id_token":token});
            if state.mode=="missing-token" {response.as_object_mut().unwrap().remove("id_token");}
            Json(response).into_response()
        }
    })).route("/userinfo",get(move |headers:HeaderMap| {let control=info_control.clone();async move {
        assert_eq!(headers["authorization"],"Bearer access");
        let control=control.lock().unwrap();
        let mut info = serde_json::json!({"sub":if control.mode=="subject" {"someone-else"} else {"subject1"},"id":"legacy-id","preferred_username":"native-oidc","name":"OIDC Person","email":"oidc@example.test"});
        match control.method.as_str() {
            "client_secret_post" => info["email_verified"] = false.into(),
            "none" => info["email_verified"] = true.into(),
            _ => {}
        }
        Json(info)
    }})).route("/forbidden",get(move ||{let calls=redirect_calls.clone();async move {calls.fetch_add(1,Ordering::SeqCst);StatusCode::BAD_REQUEST}}));
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let service = Service::new("https://main.test", Provider::Oidc);
    let metadata = serde_json::json!({"issuer":base,"authorization_endpoint":format!("{base}/authorize?state=untrusted"),"token_endpoint":format!("{base}/token"),"userinfo_endpoint":format!("{base}/userinfo"),"jwks_uri":format!("{base}/keys"),"response_types_supported":["code"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["RS256"],"token_endpoint_auth_methods_supported":["client_secret_basic","client_secret_post","none"]});
    let mut verified = None;
    for method in ["client_secret_basic", "client_secret_post", "none"] {
        control.lock().unwrap().method = method.into();
        configs.replace_one(doc!{"service":"oidc"}, doc!{"service":"oidc","clientId":"test-client","secret":if method=="none" {""} else {"test-secret"},"clientAuthMethod":method,"issuer":mongodb::bson::serialize_to_bson(&metadata).unwrap(),"requestPermissions":["profile","email"]}).upsert(true).await.unwrap();
        let start = service.start(repo, "owner").await.unwrap();
        let url = reqwest::Url::parse(&start.url).unwrap();
        let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["scope"], "openid profile email");
        assert_eq!(params["state"], start.request);
        assert_eq!(
            url.query_pairs().filter(|(key, _)| key == "state").count(),
            1
        );
        {
            let mut state = control.lock().unwrap();
            state.nonce = params["nonce"].clone();
            state.challenge = params["code_challenge"].clone();
        }
        assert!(service.finish(repo, "other", &start.request).await.is_err());
        let receipt = service
            .callback(repo, &start.request, Some("proof"))
            .await
            .unwrap()
            .unwrap();
        service
            .confirm(&start.request, &receipt, &["owner".into()])
            .unwrap();
        let Completion::Verified(identity) =
            service.finish(repo, "owner", &start.request).await.unwrap()
        else {
            panic!("missing identity")
        };
        assert!(service.finish(repo, "owner", &start.request).await.is_err());
        assert!(service
            .callback(repo, &start.request, Some("proof"))
            .await
            .is_err());
        let Verified::Oidc(oidc) = &*identity else {
            panic!("expected OIDC identity")
        };
        assert_eq!(oidc.email_verified, method == "none");
        verified = Some(identity);
    }
    for mode in [
        "issuer",
        "audience",
        "nonce",
        "expired",
        "azp",
        "missing-azp",
        "signature",
        "hash",
        "missing-token",
        "subject",
        "keys-redirect",
        "token-redirect",
    ] {
        control.lock().unwrap().mode = mode.into();
        let start = service.start(repo, "owner").await.unwrap();
        let url = reqwest::Url::parse(&start.url).unwrap();
        let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
        {
            let mut state = control.lock().unwrap();
            state.nonce = params["nonce"].clone();
            state.challenge = params["code_challenge"].clone();
        }
        service
            .callback(repo, &start.request, Some("proof"))
            .await
            .unwrap();
        assert!(
            service.finish(repo, "owner", &start.request).await.is_err(),
            "accepted {mode}"
        );
    }
    assert_eq!(redirects.load(Ordering::SeqCst), 0);
    {
        let mut state = control.lock().unwrap();
        state.mode = "multi-audience".into();
        state.rotated = true;
    }
    let start = service.start(repo, "owner").await.unwrap();
    let url = reqwest::Url::parse(&start.url).unwrap();
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    {
        let mut state = control.lock().unwrap();
        state.nonce = params["nonce"].clone();
        state.challenge = params["code_challenge"].clone();
    }
    let receipt = service
        .callback(repo, &start.request, Some("proof"))
        .await
        .unwrap()
        .unwrap();
    service
        .confirm(&start.request, &receipt, &["owner".into()])
        .unwrap();
    assert!(matches!(
        service.finish(repo, "owner", &start.request).await.unwrap(),
        Completion::Verified(_)
    ));
    let identity = verified.unwrap();
    let id = hash("oidc:original-bound-id");
    // A binding previously published under a legacy ID keeps that credential and account.
    repo.db.collection::<Document>("users").insert_one(doc!{"_id":&id,"type":"credential","profile":{"name":"Existing OIDC Name"},"services":{"oidc":{"id":"original-bound-id","issuer":&base,"subject":"subject1","email":"previous@example.test"}}}).await.unwrap();
    let login = repo.login_with_oauth(&identity, None).await.unwrap();
    let account = repo.authorize(&login.token).await.unwrap();
    assert_eq!(account.name, "Existing OIDC Name");
    assert!(!account.user.contains_key("signupKey"));
    assert!(repo
        .account_settings(&login.token)
        .await
        .unwrap()
        .emails
        .iter()
        .any(|e| e.email == "oidc@example.test" && e.verified && e.primary));
    let mut changed = (*identity).clone();
    if let Verified::Oidc(verified) = &mut changed {
        verified.refresh_token = None;
        verified.email = Some("changed@example.test".into());
        verified.email_verified = false;
    }
    let reopened = repo
        .login_with_oauth(&changed, Some(&login.token))
        .await
        .unwrap();
    assert_eq!(
        repo.authorize(&reopened.token).await.unwrap().account_id,
        account.account_id
    );
    assert!(!repo
        .account_settings(&reopened.token)
        .await
        .unwrap()
        .emails
        .iter()
        .any(|e| e.verified));
    let stored = repo
        .db
        .collection::<Document>("users")
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        presentation::string(&stored, "services.oidc.refreshToken"),
        "refresh"
    );
    assert_eq!(
        presentation::string(&stored, "services.oidc.subject"),
        "subject1"
    );
    // An unbound alias has no provenance, even if both providers advertise it.
    let users = repo.db.collection::<Document>("users");
    let legacy = doc! {"_id":hash("oidc:legacy-id"),"type":"credential",
    "profile":{"name":"Legacy account"},"services":{"oidc":{"id":"legacy-id"}}};
    users.insert_one(&legacy).await.unwrap();
    for (issuer, subject) in [
        ("https://other.test", "subject1"),
        (base.as_str(), "other-subject"),
    ] {
        let Verified::Oidc(mut other) = (*identity).clone() else {
            unreachable!()
        };
        other.issuer = issuer.into();
        other.subject = subject.into();
        let mut tx = repo.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        let row = repo.oidc_credential(&mut tx, &other).await.unwrap();
        let service_id = super::oidc::oidc_service_id(issuer, subject);
        assert_eq!(
            presentation::string(&row, "_id"),
            hash(&format!("oidc:{service_id}"))
        );
        assert_eq!(presentation::string(&row, "services.oidc.id"), service_id);
        assert_ne!(presentation::string(&row, "_id"), id);
        tx.abort_transaction().await.unwrap();

        // Legacy providers could issue an alias in any string namespace.
        users
            .update_one(
                doc! {"_id":legacy.get_str("_id").unwrap()},
                doc! {"$set":{"services.oidc.id":&service_id}},
            )
            .await
            .unwrap();
        tx.start_transaction().await.unwrap();
        assert!(repo.oidc_credential(&mut tx, &other).await.is_err());
        tx.abort_transaction().await.unwrap();
        users
            .update_one(
                doc! {"_id":legacy.get_str("_id").unwrap()},
                doc! {"$set":{"services.oidc.id":"legacy-id"}},
            )
            .await
            .unwrap();
    }
    let legacy_filter = doc! {"_id":legacy.get_str("_id").unwrap()};
    assert_eq!(
        users
            .find_one(legacy_filter.clone())
            .await
            .unwrap()
            .unwrap(),
        legacy
    );
    users.delete_one(legacy_filter).await.unwrap();
    let linked = repo
        .link_provider_credential(
            &session.token,
            crate::repository::ProviderIdentity::OAuth(&identity),
        )
        .await
        .unwrap();
    assert!(linked.credentials.iter().any(|c| c.id == id && c.login));
    let login = repo.login_with_oauth(&identity, None).await.unwrap();
    assert_eq!(
        repo.authorize(&login.token).await.unwrap().account_id,
        repo.authorize(&session.token).await.unwrap().account_id
    );
    repo.revoke(&login.token).await.unwrap();
    let root = repo.authorize(&session.token).await.unwrap();
    repo.db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":&root.account_id},
            doc! {"$pull":{"loginCredentials":{"id":&id},"nonloginCredentials":{"id":&id}}},
        )
        .await
        .unwrap();
    repo.db
        .collection::<Document>("users")
        .delete_one(doc! {"_id":id})
        .await
        .unwrap();
    settings.delete_one(doc! {"_id":"oidc"}).await.unwrap();
    configs.delete_many(doc! {"service":"oidc"}).await.unwrap();
    if let Some(saved) = saved_setting {
        settings.insert_one(saved).await.unwrap();
    }
    if let Some(saved) = saved_config {
        configs.insert_one(saved).await.unwrap();
    }
    server.abort();
}

#[test]
fn service_id_matches_the_meteor_writer() {
    assert_eq!(
        super::oidc::oidc_service_id("https://id.example/é", "user:123"),
        "oidc-v1:062dd80e4001868b16d8c5acf83b70f9cf7172a58a5b61a8d3ad165ea00f8a77"
    );
}
