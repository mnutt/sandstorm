use super::*;

#[test]
fn default_role_and_permission_overrides() {
    let roles = [
        Bson::Document(doc! {"permissions":[false,true]}),
        Bson::Document(doc! {"default":true,"permissions":[true,false]}),
    ];
    let read = HashSet::from([0]);
    let write = HashSet::from([1]);
    assert_eq!(granted_bits(None, &roles, &read), Some(read.clone()));
    assert_eq!(granted_bits(None, &roles, &write), Some(HashSet::new()));
    let modified = Bson::Document(doc! {"none":null,
    "addPermissions":[false,true],"removePermissions":[false,true]});
    assert_eq!(
        granted_bits(Some(&modified), &roles, &read),
        Some(read.clone())
    );
    assert_eq!(
        granted_bits(Some(&modified), &roles, &write),
        Some(HashSet::new())
    );
    assert_eq!(
        granted_bits(None, &[], &HashSet::new()),
        Some(HashSet::new())
    );
}

#[test]
fn role_ids_match_historical_bson_numbers() {
    let roles = [Bson::Document(doc! {"permissions":[true]})];
    let bits = HashSet::from([0]);
    for id in [Bson::Int32(0), Bson::Int64(0), Bson::Double(0.0)] {
        assert_eq!(
            granted_bits(Some(&Bson::Document(doc! {"roleId":id})), &roles, &bits),
            Some(bits.clone())
        );
    }
    assert_eq!(role_id(&Bson::Double(f64::from(u32::MAX))), Some(u32::MAX));
    for id in [
        Bson::Int32(-1),
        Bson::Int64(1 + i64::from(u32::MAX)),
        Bson::Double(0.25),
        Bson::Double(f64::NAN),
        Bson::Double(f64::INFINITY),
        Bson::Double(-1.0),
        Bson::Double(1.0 + f64::from(u32::MAX)),
        Bson::String("0".into()),
    ] {
        assert_eq!(
            granted_bits(Some(&Bson::Document(doc! {"roleId":id})), &roles, &bits),
            None
        );
    }
}

async fn permissions(repo: &Repository, grain: &str, width: usize) -> (Vec<bool>, i64) {
    let mut snapshot = repo.gateway_snapshot().await.unwrap();
    let mut until = i64::MAX;
    let mask = repo
        .effective_permissions(
            &mut snapshot,
            grain,
            Principal::Account("viewer".into()),
            width,
            &mut until,
        )
        .await
        .unwrap();
    (mask, until)
}

#[tokio::test]
#[ignore = "uses a disposable Mongo replica set"]
async fn deadline_follows_only_successful_grant_paths() {
    use mongodb::bson::DateTime;
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let grains = repo.db.collection::<Document>("grains");
    for grain in ["main", "nested"] {
        grains
            .insert_one(doc! {"_id":grain,"userId":"owner","private":true,
            "cachedViewInfo":{"permissions":[{},{}]}})
            .await
            .unwrap();
    }
    let tokens = repo.db.collection::<Document>("apiTokens");
    let early = DateTime::from_millis(DateTime::now().timestamp_millis() + 60_000);
    let late = DateTime::from_millis(early.timestamp_millis() + 60_000);
    let grant = doc! {"grainId":"main","accountId":"owner","owner":{"user":{"accountId":"viewer"}}};
    let mut rejected = grant.clone();
    rejected
        .extend(doc! {"_id":"rejected","expires":early,"requirements":[{"userIsAdmin":"absent"}]});
    let mut dead_end = grant.clone();
    dead_end.extend(doc! {"_id":"dead-end","accountId":"no-upstream-grants","roleAssignment":{"allAccess":null},"expires":early});
    let mut working = grant;
    working.extend(
        doc! {"_id":"working","roleAssignment":{"none":null,"addPermissions":[true,false]}},
    );
    tokens
        .insert_many([rejected, dead_end, working])
        .await
        .unwrap();
    // Both alternatives are visited even though only the first bit can be proved.
    assert_eq!(
        permissions(&repo, "main", 2).await,
        (vec![true, false], i64::MAX)
    );
    tokens.insert_one(doc! {"_id":"prerequisite","grainId":"nested","accountId":"owner",
        "owner":{"user":{"accountId":"nested-viewer"}},"roleAssignment":{"allAccess":null},"expires":late}).await.unwrap();
    tokens
        .update_one(
            doc! {"_id":"working"},
            doc! {"$set":{"requirements":[{"permissionsHeld":{
            "grainId":"nested","accountId":"nested-viewer","permissions":[true]}}]}},
        )
        .await
        .unwrap();
    assert_eq!(
        permissions(&repo, "main", 2).await,
        (vec![true, false], late.timestamp_millis())
    );
    assert_eq!(
        permissions(&repo, "main", 0).await,
        (vec![], late.timestamp_millis())
    );
    let mut snapshot = repo.gateway_snapshot().await.unwrap();
    let mut expired_outer = DateTime::now().timestamp_millis() - 1;
    assert!(matches!(
        repo.effective_permissions(
            &mut snapshot,
            "main",
            Principal::Account("owner".into()),
            2,
            &mut expired_outer
        )
        .await,
        Err(Error::GrainUnavailable)
    ));
}

#[tokio::test]
#[ignore = "uses a disposable Mongo replica set"]
async fn common_ancestry_is_fetched_once_per_proof() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let db = &repo.db;
    db.collection::<Document>("grains")
        .insert_one(doc! {"_id":"g","userId":"owner",
        "private":true,"cachedViewInfo":{"permissions":[{},{}]}})
        .await
        .unwrap();
    let tokens = db.collection::<Document>("apiTokens");
    tokens
        .insert_one(doc! {"_id":"prerequisite"})
        .await
        .unwrap();
    let mut parent = None;
    for i in 0..4 {
        let id = format!("parent-{i}");
        let mut row = doc! {"_id":&id,"grainId":"g","accountId":"owner","owner":{"webkey":null},"roleAssignment":{"allAccess":null}};
        if let Some(p) = parent {
            row.insert("parentToken", p);
        }
        tokens.insert_one(row).await.unwrap();
        parent = Some(id);
    }
    for i in 0..16 {
        tokens.insert_one(doc! {"_id":format!("leaf-{i}"),"grainId":"g","owner":{"user":{"accountId":"viewer"}},
            "parentToken":&parent,"requirements":[{"tokenValid":"prerequisite"}],"roleAssignment":{"none":null,"addPermissions":[true,false]}}).await.unwrap();
    }
    db.run_command(doc! {"profile":2,"filter":{"command.find":"apiTokens"}})
        .await
        .unwrap();
    assert_eq!(
        permissions(&repo, "g", 2).await,
        (vec![true, false], i64::MAX)
    );
    db.run_command(doc! {"profile":0}).await.unwrap();
    let profile = db.collection::<Document>("system.profile");
    assert_eq!(
        profile
            .count_documents(
                doc! {"command.find":"apiTokens","command.filter._id":{"$exists":true}}
            )
            .await
            .unwrap(),
        5
    );
    tokens
        .update_one(doc! {"_id":"prerequisite"}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    let mut snapshot = repo.gateway_snapshot().await.unwrap();
    assert!(!repo
        .check_permissions_held(
            &mut snapshot,
            "g",
            Principal::Account("viewer".into()),
            HashSet::new()
        )
        .await
        .unwrap());
}
