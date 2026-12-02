//! Restore and drop grain-owned native driver tokens over the private backend RPC.
use super::*;

#[derive(PartialEq)]
pub(crate) enum SavedDriver {
    Legacy,
    WakeLock(super::super::WakeLock, Document),
    NotificationHandle(Document),
    Identity(super::super::IdentityGrant),
    Object {
        bytes: Vec<u8>,
        provider: super::super::GrainStart,
        parent: String,
    },
    View(Document),
    Network(network::NetworkChoice, Document),
    Http(HttpGrant),
    Email(EmailCapability, Document),
}

#[derive(Clone, Copy)]
enum RestoreOwner<'a> {
    Grain(&'a str),
    Scheduler(&'a str),
}

async fn before_object_expiry(
    until: i64,
    recheck: impl std::future::Future<Output = Result<i64, Error>>,
) -> Result<i64, Error> {
    if until == i64::MAX {
        return recheck.await;
    }
    let remaining = until.saturating_sub(DateTime::now().timestamp_millis());
    if remaining <= 0 {
        return Err(Error::GrainUnavailable);
    }
    tokio::select! {
        biased;
        _ = tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)) => Err(Error::GrainUnavailable),
        result = recheck => result,
    }
}

#[cfg(test)]
#[tokio::test]
async fn pending_object_recheck_expires_at_previous_deadline() {
    let until = DateTime::now().timestamp_millis() + 25;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        before_object_expiry(until, std::future::pending()),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::GrainUnavailable)));
}

impl Repository {
    pub(super) async fn object_provider(
        &self,
        tx: &mut ClientSession,
        source: &str,
    ) -> Result<super::super::GrainStart, Error> {
        let row = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":source,"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(doc! {"appId":1,"packageId":1,"userId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.provider_grain"))?
            .ok_or(Error::GrainUnavailable)?;
        self.grain_start(tx, &row).await
    }
    pub(super) async fn app_reference(
        &self,
        tx: &mut ClientSession,
        root: &Document,
    ) -> Result<Vec<u8>, Error> {
        let row = self
            .db
            .collection::<Document>("apiTokens")
            .find_one(doc! {"_id":root.get_str("_id").map_err(|_| Error::GrainUnavailable)?})
            .projection(doc! {"objectId.appRef":1})
            .session(tx)
            .await
            .map_err(storage_error("powerbox.app_ref"))?
            .ok_or(Error::GrainUnavailable)?;
        row.get_document("objectId")
            .and_then(|o| o.get_binary_generic("appRef"))
            .cloned()
            .map_err(|_| Error::GrainUnavailable)
    }

    pub(crate) async fn consume_identity_proof(
        &self,
        stage: &str,
        token: &str,
    ) -> Result<Document, Error> {
        // Consume only the token sealed for this call. Removing it before
        // validation also cleans up a mistyped or revoked proof.
        self.db
            .collection::<Document>("apiTokens")
            .find_one_and_delete(
                doc! {"_id":token_hash(token),"owner":{"clientPowerboxOffer":{"sessionId":stage}}},
            )
            .projection(Self::sharing_token_fields())
            .await
            .map_err(storage_error("identity.consume_proof"))?
            .ok_or(Error::Forbidden)
    }

    pub(in crate::repository) async fn identity_proof_account(
        &self,
        tx: &mut ClientSession,
        leaf: &Document,
    ) -> Result<String, Error> {
        let mut first = Vec::new();
        let root = self
            .authorized_object_root(tx, leaf.clone(), &mut first, |_| {})
            .await?
            .ok_or(Error::Forbidden)?;
        let account = string(&root, "frontendRef.identity");
        if account.is_empty() {
            return Err(Error::Forbidden);
        }
        first.retain(|id| Some(id.as_str()) != leaf.get_str("_id").ok());
        self.consume_first_uses(tx, first).await?;
        Ok(account)
    }

    pub(crate) async fn grain_identity_from_proof(
        &self,
        grain: &str,
        stage: &str,
        token: &str,
    ) -> Result<Vec<u8>, Error> {
        let leaf = self.consume_identity_proof(stage, token).await?;
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("identity.session"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("identity.begin"))?;
            let account = self.identity_proof_account(&mut tx, &leaf).await?;
            let target = self
                .db
                .collection::<Document>("grains")
                .find_one(doc! {"_id":grain})
                .projection(doc! {"userId":1,"identityId":1,"private":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("identity.grain"))?
                .ok_or(Error::GrainUnavailable)?;
            let user = self
                .db
                .collection::<Document>("users")
                .find_one(doc! {"_id":account})
                .projection(
                    doc! {"profile.identicon":1,"loginCredentials":1,"nonloginCredentials":1},
                )
                .session(&mut tx)
                .await
                .map_err(storage_error("identity.account"))?
                .ok_or(Error::GrainUnavailable)?;
            let id = self
                .grain_identity(
                    &mut tx,
                    grain,
                    target
                        .get_str("userId")
                        .map_err(|_| Error::GrainUnavailable)?,
                    target.get_str("identityId").ok(),
                    truth(target.get("private")),
                    &user,
                )
                .await?;
            let bytes = super::super::grain_sessions::unhex(&id, 32)?;
            writes::commit_once_more_if_unknown(&mut tx).await?;
            Ok(bytes)
        })
        .await
    }

    // A restored app capability can return other capabilities. Keep its backend
    // connection and the supervisor membrane bound to the saved token's lifetime.
    pub(in crate::repository) async fn active_callback_grain(
        &self,
        tx: &mut ClientSession,
        id: &str,
    ) -> Result<(), Error> {
        super::super::observation::network_read("grains", id);
        self.db
            .collection::<Document>("grains")
            .find_one(super::super::scheduled_jobs::eligible_grain(id))
            .projection(doc! {"_id":1})
            .session(tx)
            .await
            .map_err(storage_error("object.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        Ok(())
    }

    pub(crate) async fn check_wake_callback(
        &self,
        grain: &str,
        template: &Document,
    ) -> Result<(), Error> {
        let mut snapshot = self.gateway_snapshot().await?;
        self.active_callback_grain(&mut snapshot, grain).await?;
        self.check_grant_conditions(&mut snapshot, template).await
    }

    pub(crate) async fn save_wake_callback(
        &self,
        grain: &str,
        template: &Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        let secret = super::super::new_sturdy_ref()?;
        let owner = super::super::app_services::document(owner.into())?;
        let mut row = template.clone();
        http::seal_template(&mut row, &secret)?;
        row.extend(doc! {"_id":token_hash(&secret),"owner":owner,"created":DateTime::now()});
        let saved = writes::retry_aborted(|| self.insert_checked_grant(&row, Some(grain))).await;
        if matches!(&saved, Err(Error::Storage(failure))
            if failure.kind == super::super::error::StorageFailureKind::CommitUnknown)
        {
            // Even a lost commit reply can leave this child in Mongo. Only the issuer knows its key.
            self.release_undelivered_wake_child(&string(&row, "owner.grain.grainId"), &secret)
                .await?;
        }
        saved?;
        Ok(secret)
    }

    pub(crate) async fn release_undelivered_wake_child(
        &self,
        holder: &str,
        token: &str,
    ) -> Result<(), Error> {
        writes::retry_cleanup(|| self.drop_driver(holder, token)).await?;
        Ok(())
    }

    async fn object_deadline(
        &self,
        template: &Document,
        provider: &str,
        scheduler: Option<&str>,
    ) -> Result<i64, Error> {
        let mut tx = self.gateway_snapshot().await?;
        self.active_callback_grain(&mut tx, provider).await?;
        if let Some(id) = scheduler.filter(|id| *id != provider) {
            self.active_callback_grain(&mut tx, id).await?;
        }
        self.grant_deadline(&mut tx, template).await
    }

    pub(crate) async fn prepare_object_watch(
        self: &std::sync::Arc<Self>,
        template: &Document,
        provider: &str,
        scheduler: Option<&str>,
    ) -> Result<impl std::future::Future<Output = ()> + 'static + use<>, Error> {
        let watch = self.network_watch(None);
        let mut changes = watch.changes.subscribe();
        let epoch = changes.borrow().epoch;
        let mut until = watch
            .stable_read(&mut changes, epoch, || {
                self.object_deadline(template, provider, scheduler)
            })
            .await?;
        if until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }

        let repo = self.clone();
        let template = template.clone();
        let provider = provider.to_owned();
        let scheduler = scheduler.map(str::to_owned);
        Ok(async move {
            loop {
                let recheck = async {
                    changes
                        .changed()
                        .await
                        .map_err(|_| Error::GrainUnavailable)?;
                    watch
                        .stable_read(&mut changes, epoch, || {
                            repo.object_deadline(&template, &provider, scheduler.as_deref())
                        })
                        .await
                };
                match before_object_expiry(until, recheck).await {
                    Ok(next) => until = next,
                    Err(_) => return,
                }
            }
        })
    }

    pub(crate) async fn drop_driver(
        &self,
        grain: &str,
        token: &str,
    ) -> Result<Option<super::super::WakeLock>, Error> {
        if grain.is_empty() {
            return Err(Error::Forbidden);
        }
        let id = token_hash(token);
        let owned = doc! {
            "_id": &id,
            "$expr":{"$and":[
                {"$eq":["$owner", {"grain":"$owner.grain"}]},
                {"$eq":["$owner.grain.grainId", {"$literal":grain}]}
            ]}
        };
        // Only direct app objects and tokens without an object have no supervisor cleanup.
        let needs_hook = doc! {"$or":[
            {"$ne":[{"$type":"$frontendRef.notificationHandle"}, "missing"]},
            {"$ne":[{"$type":"$objectId.wakeLockNotification"}, "missing"]},
            {"$and":[
                {"$ne":[{"$type":"$objectId"}, "missing"]},
                {"$ne":[{"$type":"$objectId.appRef"}, "binData"]}
            ]}
        ]};
        let tokens = self.db.collection::<Document>("apiTokens");
        let ordinary = doc! {"$and":[owned.clone(), {"$expr":{"$and":[
            {"$not":[&needs_hook]},
            {"$eq":[{"$ifNull":["$hasApiHost", false]}, false]}
        ]}}]};
        if tokens
            .delete_one(ordinary)
            .await
            .map_err(storage_error("driver.drop"))?
            .deleted_count
            != 0
        {
            return Ok(None);
        }

        writes::retry_aborted(|| async {
            let err = |e| storage_error("driver.drop")(e);
            let mut tx = self.db.client().start_session().await.map_err(err)?;
            tx.start_transaction().await.map_err(err)?;
            let row = tokens
                .find_one(owned.clone())
                .projection(doc! {
                    "hasApiHost":1,
                    "frontendRef.notificationHandle":1, "objectId.wakeLockNotification":1,
                    "grainId":1, "needsHook":&needs_hook
                })
                .session(&mut tx)
                .await
                .map_err(err)?;
            let Some(row) = row else {
                return Ok(None);
            };
            let wake = if let Some(handle) = at(&row, "frontendRef.notificationHandle") {
                let key = handle
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::GrainUnavailable)?;
                self.release_notification_handle(&mut tx, key, Some(&id))
                    .await?
            } else if row.get_bool("needsHook").map_err(|_| Error::Unavailable)? {
                let source = row
                    .get_str("grainId")
                    .map_err(|_| Error::GrainUnavailable)?;
                Some(super::super::WakeLock::from_record(source, token, &row)?)
            } else {
                None
            };
            if let Some(wake) = &wake {
                self.queue_wake_release(&mut tx, wake).await?;
            }
            tokens
                .delete_one(doc! {"_id":&id})
                .session(&mut tx)
                .await
                .map_err(err)?;
            if truth(row.get("hasApiHost")) {
                self.db
                    .collection::<Document>("apiHosts")
                    .delete_many(doc! {"hash2":token_hash(&id)})
                    .session(&mut tx)
                    .await
                    .map_err(err)?;
            }
            writes::commit_once_more_if_unknown(&mut tx).await?;
            Ok(wake)
        })
        .await
    }

    pub(crate) async fn restore_driver(
        &self,
        grain: &str,
        token: &str,
    ) -> Result<SavedDriver, Error> {
        if grain.is_empty() {
            return Err(Error::Forbidden);
        }
        self.restore_owned_driver(RestoreOwner::Grain(grain), token, None)
            .await
    }

    pub(crate) async fn scheduled_callback(
        &self,
        grain: &str,
        token: &str,
    ) -> Result<SavedDriver, Error> {
        self.restore_owned_driver(RestoreOwner::Scheduler(grain), token, None)
            .await
    }

    pub(crate) async fn admit_driver(
        &self,
        grain: &str,
        token: &str,
        expected: &SavedDriver,
    ) -> Result<(), Error> {
        self.restore_owned_driver(RestoreOwner::Grain(grain), token, Some(expected))
            .await?;
        Ok(())
    }

    pub(crate) async fn admit_scheduled_callback(
        &self,
        grain: &str,
        token: &str,
        expected: &SavedDriver,
    ) -> Result<(), Error> {
        self.restore_owned_driver(RestoreOwner::Scheduler(grain), token, Some(expected))
            .await?;
        Ok(())
    }

    async fn restore_owned_driver(
        &self,
        caller: RestoreOwner<'_>,
        token: &str,
        expected: Option<&SavedDriver>,
    ) -> Result<SavedDriver, Error> {
        self.with_resume_quota(|| self.restore_owned_driver_once(caller, token, expected))
            .await
    }

    async fn restore_owned_driver_once(
        &self,
        caller: RestoreOwner<'_>,
        token: &str,
        expected: Option<&SavedDriver>,
    ) -> Result<SavedDriver, Error> {
        let hash = token_hash(token);
        writes::retry_aborted(|| async {
            let mut tx = self.object_admission_session(expected.is_some()).await?;
            let row = self.sharing_token(&mut tx, &hash).await?;
            let owner = row.get_document("owner").map_err(|_| Error::Forbidden)?;
            let permitted = match caller {
                RestoreOwner::Grain(grain) => {
                    owner.len() == 1 && string(owner, "grain.grainId") == grain
                }
                RestoreOwner::Scheduler(grain) => {
                    self.active_callback_grain(&mut tx, grain).await?;
                    *owner == doc! {"frontend":Bson::Null} && !row.contains_key("accountId")
                }
            };
            if !permitted {
                return Err(Error::Forbidden);
            }
            let mut first = Vec::new();
            let driver = if row.contains_key("accountId") {
                let account = row
                    .get_str("accountId")
                    .map_err(|_| Error::GrainUnavailable)?
                    .to_owned();
                let (_, target, _) = self
                    .authorized_view_chain(&mut tx, &hash, row, |id| first.push(id.to_owned()))
                    .await?
                    .ok_or(Error::GrainUnavailable)?;
                // Inherit the saved vertex's effective permissions. Every use
                // and descendant save still traverses its role and requirements.
                SavedDriver::View(doc! {
                    "grainId":target, "accountId":account, "parentToken":&hash,
                    "roleAssignment":{"allAccess":Bson::Null}, "requirements":[],
                })
            } else {
                let mut parents = Vec::new();
                let root = self
                    .authorized_capability_root(&mut tx, row, &mut first, |row| {
                        parents.push(http::parent_link(row))
                    })
                    .await?
                    .ok_or(Error::GrainUnavailable)?;
                let mut template = doc! {"parentToken":&hash,"requirements":[]};
                if root.get_str("appRefType").ok() == Some("binData") {
                    let source = root
                        .get_str("grainId")
                        .map_err(|_| Error::GrainUnavailable)?;
                    SavedDriver::Object {
                        bytes: self.app_reference(&mut tx, &root).await?,
                        provider: self.object_provider(&mut tx, source).await?,
                        parent: hash.clone(),
                    }
                } else if matches!(caller, RestoreOwner::Scheduler(_)) {
                    return Err(Error::GrainUnavailable);
                } else if root.get_str("objectType").ok() == Some("missing")
                    && !root.contains_key("frontendRef")
                {
                    template.insert(
                        "grainId",
                        root.get_str("grainId")
                            .map_err(|_| Error::GrainUnavailable)?,
                    );
                    self.check_claimed_view(&mut tx, &template).await?;
                    SavedDriver::View(template)
                } else if let Some(kind) = network::from_root(&root)? {
                    SavedDriver::Network(kind, template)
                } else if let Some(account) = at(&root, "frontendRef.identity") {
                    SavedDriver::Identity(super::super::IdentityGrant::from_reference(
                        account, template,
                    )?)
                } else if let Some(kind) = EmailCapability::from_root(&root)? {
                    SavedDriver::Email(kind, template)
                } else if let Some(http) = at(&root, "frontendRef.http").and_then(Bson::as_document)
                {
                    // The presented token unlocks the credential. A subsequent save
                    // derives from this token so dropping it revokes the descendant.
                    let mut grant =
                        HttpGrant::open(token, &parents, http.clone(), Document::new())?;
                    template.insert("parentTokenKey", token);
                    grant.template = template;
                    SavedDriver::Http(grant)
                } else if let Some(handle) = at(&root, "frontendRef.notificationHandle") {
                    handle
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or(Error::GrainUnavailable)?;
                    SavedDriver::NotificationHandle(template)
                } else if root.get_str("wakeLockType").ok() != Some("missing") {
                    let grain = root
                        .get_str("grainId")
                        .map_err(|_| Error::GrainUnavailable)?;
                    self.active_callback_grain(&mut tx, grain).await?;
                    let key =
                        http::root_secret(token, &parents, None)?.ok_or(Error::GrainUnavailable)?;
                    let wake = super::super::WakeLock::from_record(grain, &key, &root)?;
                    template.insert("parentTokenKey", token);
                    SavedDriver::WakeLock(wake, template)
                } else if root.get_document("frontendRef").is_ok_and(|reference| {
                    reference.keys().any(|field| {
                        matches!(
                            field.as_str(),
                            "stripePaymentSource" | "stripePaymentAcceptor" | "stripePayment"
                        )
                    })
                }) {
                    // The legacy restorer consumes first use after it rechecks the presented token.
                    SavedDriver::Legacy
                } else {
                    return Err(Error::GrainUnavailable);
                }
            };
            if let Some(expected) = expected {
                if expected != &driver {
                    return Err(Error::GrainUnavailable);
                }
                self.consume_first_uses(&mut tx, first).await?;
                writes::commit_once_more_if_unknown(&mut tx).await?;
            }
            Ok(driver)
        })
        .await
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn driver_admission_spends_only_for_the_prepared_target() {
    let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
    let tokens = repo.db.collection::<Document>("apiTokens");
    let id = token_hash("saved-identity");
    let until = DateTime::from_millis(DateTime::now().timestamp_millis() + 120_000);
    tokens
        .insert_one(doc! {"_id":&id,"frontendRef":{"identity":"first"},
        "owner":{"grain":{"grainId":"requester"}},"expiresIfUnused":until})
        .await
        .unwrap();
    let prepared = repo
        .restore_driver("requester", "saved-identity")
        .await
        .unwrap();
    let unused = doc! {"_id":&id,"expiresIfUnused":until};
    assert!(tokens.find_one(unused.clone()).await.unwrap().is_some());
    tokens
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"frontendRef.identity":"second"}},
        )
        .await
        .unwrap();
    assert!(repo
        .admit_driver("requester", "saved-identity", &prepared)
        .await
        .is_err());
    assert!(tokens.find_one(unused.clone()).await.unwrap().is_some());
    let current = repo
        .restore_driver("requester", "saved-identity")
        .await
        .unwrap();
    repo.admit_driver("requester", "saved-identity", &current)
        .await
        .unwrap();
    assert!(tokens.find_one(unused).await.unwrap().is_none());
    repo.admit_driver("requester", "saved-identity", &current)
        .await
        .unwrap();
}
