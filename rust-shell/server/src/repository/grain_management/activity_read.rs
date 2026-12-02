//! A foreground view acknowledges only the account's own grain or saved recipient entries.
use crate::repository::{hash, storage_error, Error, Repository, ViewOfferLease};
use mongodb::bson::{doc, DateTime, Document};

impl Repository {
    pub(crate) async fn acknowledge_grain_activity(
        &self,
        lease: &str,
        binding: ViewOfferLease<'_>,
        expected_grain: Option<&str>,
    ) -> Result<(), Error> {
        let login_key = match binding {
            ViewOfferLease::Account { login } => hash(login),
            ViewOfferLease::Shared { login_key, .. } => {
                login_key.ok_or(Error::Unauthorized)?.into()
            }
        };
        let mut selector = binding.selector(lease)?;
        if let Some(grain) = expected_grain {
            selector.insert("grainId", grain);
        }
        selector.insert("powerboxRequest", doc! {"$exists":false});
        let mut write = self.begin_write_with_key(&login_key).await?;
        let (tx, account) = write.parts();
        selector.insert("userId", &account.account_id);
        let outcome = async {
            let bound = self.db.collection::<Document>("sessions")
                .find_one(selector).projection(doc! {"_id":1}).session(&mut *tx).await
                .map_err(storage_error("activity_read.binding"))?;
            if bound.is_none() { return Err(Error::GrainUnavailable); }
            let authority = self.session_authority(tx, lease).await?;
            let grain = authority.row.get_str("grainId").map_err(|_| Error::GrainUnavailable)?;
            let mut until = authority.until;
            if !lease.starts_with("ro-") {
                self.effective_permissions(tx, grain, authority.principal, 0, &mut until).await?;
            }
            if authority.grain.get_str("userId").ok() == Some(&account.account_id) {
                self.db.collection::<Document>("grains").update_one(
                    doc! {"_id":grain,"userId":&account.account_id,"ownerSeenAllActivity":{"$ne":true}},
                    doc! {"$set":{"ownerSeenAllActivity":true}},
                ).session(&mut *tx).await.map_err(storage_error("activity_read.owner"))?;
            } else {
                self.db.collection::<Document>("apiTokens").update_many(
                    doc! {"grainId":grain,"owner.user.accountId":&account.account_id,
                        "owner.user.denormalizedGrainMetadata":{"$exists":true},
                        "objectId":{"$exists":false},"revoked":{"$ne":true},
                        "trashed":{"$exists":false},"suspended":{"$exists":false},
                        "owner.user.seenAllActivity":{"$ne":true}},
                    doc! {"$set":{"owner.user.seenAllActivity":true}},
                ).session(&mut *tx).await.map_err(storage_error("activity_read.recipient"))?;
            }
            if until <= DateTime::now().timestamp_millis() { return Err(Error::GrainUnavailable); }
            Ok(())
        }.await;
        write.finish(outcome).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::test_replica::fixture;

    #[tokio::test]
    #[ignore = "owns an isolated Mongo replica set"]
    async fn foreground_read_uses_the_active_account_lease_and_only_its_entries() {
        let (_dir, _mongo, repo) = fixture().await;
        let login = repo
            .login_with_dev_account("Alice", true, None)
            .await
            .unwrap()
            .token;
        let account = repo.authorize(&login).await.unwrap().account_id;
        let binding = ViewOfferLease::Account { login: &login };
        let grains = repo.db.collection::<Document>("grains");
        grains
            .insert_many([
                doc! {"_id":"mine","userId":&account,"identityId":"owner-id","private":true},
                doc! {"_id":"shared","userId":"bob","private":true},
            ])
            .await
            .unwrap();
        let tokens = repo.db.collection::<Document>("apiTokens");
        for (id, recipient, seen) in [
            ("first", account.as_str(), true),
            ("second", account.as_str(), false),
            ("other", "another", false),
        ] {
            tokens.insert_one(doc! {"_id":id,"grainId":"shared","accountId":"bob","roleAssignment":{"allAccess":null},
                "owner":{"user":{"accountId":recipient,"seenAllActivity":seen,"denormalizedGrainMetadata":{}}}}).await.unwrap();
        }
        for (lease, grain, field) in [
            ("ro-own", "mine", "rustOwnerLogin"),
            ("rr-share", "shared", "rustRecipientLogin"),
        ] {
            repo.db
                .collection::<Document>("sessions")
                .insert_one(doc! {"_id":lease, "grainId":grain, "rustShellSession":true,
                "userId":&account,"identityId":"owner-id",(field):hash(&login),
                "rustShellLeaseExpires":DateTime::now().timestamp_millis()+60000})
                .await
                .unwrap();
        }
        let unread = |rows: Vec<crate::read_model::Grain>, id: &str| {
            rows.into_iter().find(|r| r.key == id).unwrap().unread
        };
        let rows = repo.grains(&account, 0, None).await.unwrap().0;
        assert!(unread(rows.clone(), "mine") && unread(rows, "shared"));
        assert!(repo
            .acknowledge_grain_activity("ro-own", binding, Some("shared"))
            .await
            .is_err());
        repo.acknowledge_grain_activity("ro-own", binding, Some("mine"))
            .await
            .unwrap();
        repo.acknowledge_grain_activity("rr-share", binding, Some("shared"))
            .await
            .unwrap();
        let rows = repo.grains(&account, 0, None).await.unwrap().0;
        assert!(!unread(rows.clone(), "mine") && !unread(rows, "shared"));
        assert_eq!(
            tokens
                .count_documents(doc! {"_id":"other","owner.user.seenAllActivity":false})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            grains
                .count_documents(doc! {"_id":"shared","ownerSeenAllActivity":{"$exists":false}})
                .await
                .unwrap(),
            1
        );
        let mut menu = repo.root_watch();
        let before = menu.root_snapshot(&repo, &login, None).await.unwrap();
        assert!(!unread(before.grains, "mine"));
        grains
            .update_one(
                doc! {"_id":"mine"},
                doc! {"$unset":{"ownerSeenAllActivity":1}},
            )
            .await
            .unwrap();
        let after = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            menu.root_snapshot(&repo, &login, Some(&before.version)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_ne!(before.version, after.version);
        assert!(unread(after.grains, "mine"));
    }

    #[tokio::test]
    #[ignore = "owns an isolated Mongo replica set"]
    async fn foreground_read_requires_a_revealed_shared_lease_and_an_existing_personal_entry() {
        use crate::repository::{token_hash, SharedMount};
        let (_dir, _mongo, repo) = fixture().await;
        let login = repo
            .login_with_dev_account("Bob", true, None)
            .await
            .unwrap()
            .token;
        let key = hash(&login);
        let account = repo.authorize(&login).await.unwrap().account_id;
        let webkey = "test-shared-source";
        let mount = SharedMount {
            origin: "https://example.org",
            domain: None,
            cookie: None,
        };
        let binding = |login_key| ViewOfferLease::Shared {
            scope: "scope",
            webkey,
            login_key,
            mount,
        };
        let sessions = repo.db.collection::<Document>("sessions");
        let tokens = repo.db.collection::<Document>("apiTokens");
        repo.db
            .collection::<Document>("grains")
            .insert_one(doc! {
                "_id":"shared","userId":"owner","private":true,
            })
            .await
            .unwrap();
        tokens
            .insert_one(
                doc! {"_id":token_hash(webkey),"grainId":"shared","accountId":"owner",
                "roleAssignment":{"allAccess":null}},
            )
            .await
            .unwrap();
        let mut session = doc! {"_id":"rs-guest","grainId":"shared","rustShellSession":true,
        "parentOrigin":mount.origin,"hashedToken":token_hash(webkey),"rustSharedScope":"scope",
        "rustShellLeaseExpires":DateTime::now().timestamp_millis()+60000};
        sessions.insert_one(session.clone()).await.unwrap();
        assert!(repo
            .acknowledge_grain_activity("rs-guest", binding(None), None)
            .await
            .is_err());
        assert!(repo
            .acknowledge_grain_activity("rs-guest", binding(Some(&key)), None)
            .await
            .is_err());
        session.extend(doc! {"_id":"rs-revealed","userId":&account,"identityId":"identity","rustSharedLogin":&key});
        sessions.insert_one(session).await.unwrap();
        let revealed = binding(Some(&key));
        repo.acknowledge_grain_activity("rs-revealed", revealed, None)
            .await
            .unwrap();
        assert_eq!(
            tokens
                .count_documents(doc! {"owner.user.accountId":&account})
                .await
                .unwrap(),
            0
        );
        tokens
            .insert_one(
                doc! {"_id":"personal","grainId":"shared","accountId":"owner","owner":{"user":{
                "accountId":&account,"denormalizedGrainMetadata":{}}}},
            )
            .await
            .unwrap();
        repo.acknowledge_grain_activity("rs-revealed", revealed, None)
            .await
            .unwrap();
        assert_eq!(
            tokens
                .count_documents(doc! {"_id":"personal","owner.user.seenAllActivity":true})
                .await
                .unwrap(),
            1
        );
        tokens
            .update_one(
                doc! {"_id":token_hash(webkey)},
                doc! {"$set":{"revoked":true}},
            )
            .await
            .unwrap();
        assert!(repo
            .acknowledge_grain_activity("rs-revealed", revealed, None)
            .await
            .is_err());
    }
}
