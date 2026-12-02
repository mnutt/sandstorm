//! Log access follows the current owner login even while a supervisor stays attached.
use super::{
    denied, grain_management::validate_id, observation::network_read, sessions::session_key,
    storage_error, Error, GrainStart, Repository,
};
use mongodb::{
    bson::{doc, DateTime, Document},
    ClientSession,
};

impl Repository {
    async fn log_owner_grain(
        &self,
        tx: &mut ClientSession,
        key: &str,
        id: &str,
    ) -> Result<(Document, i64), Error> {
        network_read("rustShellLinkedSessions", key);
        let link = self
            .db
            .collection::<Document>("rustShellLinkedSessions")
            .find_one(doc! {"_id":key})
            .projection(doc! {"accountId":1,"loginHash":1,"expires":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_log.link"))?
            .ok_or_else(denied)?;
        let owner = link.get_str("accountId").map_err(|_| denied())?;
        let login = link.get_str("loginHash").map_err(|_| denied())?;
        network_read("users", owner);
        let user_filter = doc! {
            "_id":owner, "suspended":{"$exists":false},
            "loginCredentials":{"$exists":true}, "services.resume.loginTokens.hashedToken":login,
        };
        let login_fields = doc! {"loginCredentials":1,"expires":1,"services.resume.loginTokens":1};
        let user = self
            .db
            .collection::<Document>("users")
            .find_one(user_filter)
            .projection(login_fields)
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_log.owner"))?
            .ok_or_else(denied)?;
        let account = self.account_from_documents(&link, user)?;
        network_read("grains", id);
        let grain_filter =
            doc! {"_id":id,"userId":owner,"trashed":{"$exists":false},"suspended":{"$ne":true}};
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(grain_filter)
            .projection(doc! {"userId":1,"packageId":1,"appId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1})
            .session(tx)
            .await
            .map_err(storage_error("grain_log.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        Ok((grain, account.expires))
    }

    pub(crate) async fn authorized_grain_log(
        &self,
        token: &str,
        grain_id: &str,
    ) -> Result<GrainStart, Error> {
        validate_id(grain_id)?;
        let key = session_key(token)?;
        let mut tx = self.gateway_snapshot().await?;
        let (grain, expires) = self.log_owner_grain(&mut tx, &key, grain_id).await?;
        let launch = self.grain_start(&mut tx, &grain).await?;
        if expires <= DateTime::now().timestamp_millis() {
            return Err(denied());
        }
        Ok(launch)
    }

    /// Suitable for NetworkWatch::track after attaching and whenever its dependencies change.
    /// The returned Unix millisecond deadline also bounds access without a Mongo write.
    pub(crate) async fn check_grain_log_access(&self, token: &str, id: &str) -> Result<i64, Error> {
        validate_id(id)?;
        let key = session_key(token)?;
        let mut tx = self.gateway_snapshot().await?;
        let (_, expires) = self.log_owner_grain(&mut tx, &key, id).await?;
        if expires <= DateTime::now().timestamp_millis() {
            return Err(denied());
        }
        Ok(expires)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{hash, test_replica::fixture};
    use std::time::Duration;

    struct Login {
        token: String,
        expires: i64,
        issued: i64,
    }
    async fn login(repo: &Repository, name: &str, digit: char) -> Login {
        let token = digit.to_string().repeat(64);
        let issued = DateTime::now().timestamp_millis();
        let expires = issued + 3_600_000;
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .insert_one(
                doc! {"_id":hash(&token),"accountId":name,"loginHash":"current","expires":expires},
            )
            .await
            .unwrap();
        repo.db.collection::<Document>("users").insert_one(doc!{"_id":name,"type":"account","loginCredentials":[],
            "services":{"resume":{"loginTokens":[{"hashedToken":"old","when":DateTime::from_millis(0)},{"hashedToken":"current","when":DateTime::from_millis(issued)}]}}})
            .await.unwrap();
        Login {
            token,
            expires,
            issued,
        }
    }
    async fn grain(repo: &Repository) {
        repo.db.collection::<Document>("grains").insert_one(doc!{"_id":"example","userId":"owner","appId":"editor","packageId":"pkg","private":false}).await.unwrap();
        repo.db.collection::<Document>("packages").insert_one(doc!{"_id":"pkg","appId":"editor","status":"ready","manifest":{"continueCommand":{"argv":["/run","--resume"],"environ":[{"key":"LANG","value":"C"}]}}}).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn owner_only_start_and_manifest_free_live_check() {
        let (_directory, _mongo, repo) = fixture().await;
        let owner = login(&repo, "owner", 'a').await;
        let other = login(&repo, "recipient", 'b').await;
        grain(&repo).await;
        let coll = |name| repo.db.collection::<Document>(name);
        coll("users")
            .update_one(doc! {"_id":"recipient"}, doc! {"$set":{"isAdmin":true}})
            .await
            .unwrap();
        coll("apiTokens").insert_one(doc!{"_id":"share","grainId":"example","owner":{"user":{"accountId":"recipient"}},"roleAssignment":{"allAccess":null}}).await.unwrap();
        for id in ["example", "missing"] {
            assert!(matches!(
                repo.authorized_grain_log(&other.token, id).await,
                Err(Error::GrainUnavailable)
            ));
            assert_eq!(
                repo.check_grain_log_access(&other.token, id).await,
                Err(Error::GrainUnavailable)
            );
        }
        let start = repo
            .authorized_grain_log(&owner.token, "example")
            .await
            .unwrap();
        assert_eq!(
            (&*start.owner, &*start.grain, &*start.package),
            ("owner", "example", "pkg")
        );
        assert!(!start.dev);
        assert_eq!(start.command.argv, ["/run", "--resume"]);
        assert_eq!(start.command.environ[0].key, "LANG");
        assert_eq!(
            repo.check_grain_log_access(&owner.token, "example")
                .await
                .unwrap(),
            owner.expires
        );

        coll("settings")
            .insert_many([
                doc! {"_id":"quotaEnabled","value":true},
                doc! {"_id":"quotaLdapEnabled","value":true},
            ])
            .await
            .unwrap();
        coll("users")
            .update_one(
                doc! {"_id":"owner"},
                doc! {"$set":{"storageUsage":200,"cachedStorageQuota":100}},
            )
            .await
            .unwrap();
        assert!(matches!(
            repo.authorized_grain_log(&owner.token, "example").await,
            Err(Error::Invalid(
                "The owner is over the quota for running grains."
            ))
        ));
        coll("settings")
            .update_one(doc! {"_id":"quotaEnabled"}, doc! {"$set":{"value":false}})
            .await
            .unwrap();
        coll("packages")
            .update_one(doc! {"_id":"pkg"}, doc! {"$set":{"status":"failed"}})
            .await
            .unwrap();
        assert!(matches!(
            repo.authorized_grain_log(&owner.token, "example").await,
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            repo.check_grain_log_access(&owner.token, "example")
                .await
                .unwrap(),
            owner.expires
        );
        coll("devpackages").insert_one(doc!{"_id":"dev","appId":"editor","mountProc":true,"manifest":{"continueCommand":{"args":["/dev-run"]}}}).await.unwrap();
        coll("grains")
            .update_one(doc! {"_id":"example"}, doc! {"$set":{"suspended":false}})
            .await
            .unwrap();
        let dev = repo
            .authorized_grain_log(&owner.token, "example")
            .await
            .unwrap();
        assert_eq!(dev.package, "dev");
        assert!(dev.dev && dev.mount_proc);
        assert_eq!(dev.command.argv, ["/dev-run"]);
        for change in [
            doc! {"$set":{"suspended":true}},
            doc! {"$unset":{"suspended":1},"$set":{"trashed":DateTime::now()}},
            doc! {"$unset":{"trashed":1},"$set":{"userId":"recipient"}},
        ] {
            coll("grains")
                .update_one(doc! {"_id":"example"}, change)
                .await
                .unwrap();
            assert!(matches!(
                repo.authorized_grain_log(&owner.token, "example").await,
                Err(Error::GrainUnavailable)
            ));
            assert_eq!(
                repo.check_grain_log_access(&owner.token, "example").await,
                Err(Error::GrainUnavailable)
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn tracked_log_access_expires_and_observes_revocation() {
        let (_directory, _mongo, repo) = fixture().await;
        let owner = login(&repo, "owner", 'a').await;
        grain(&repo).await;
        let login_limit = owner.issued + 90 * 86_400_000;
        let links = repo.db.collection::<Document>("rustShellLinkedSessions");
        let users = repo.db.collection::<Document>("users");
        let key = doc! {"_id":hash(&owner.token)};
        links
            .update_one(key.clone(), doc! {"$set":{"expires":login_limit+1000}})
            .await
            .unwrap();
        assert_eq!(
            repo.check_grain_log_access(&owner.token, "example")
                .await
                .unwrap(),
            login_limit
        );
        let watch = repo.network_watch(None);
        let mut changed = watch.changes.subscribe();
        tokio::time::timeout(Duration::from_secs(10), changed.wait_for(|s| s.ready))
            .await
            .unwrap()
            .unwrap();
        let prove = || watch.track(repo.check_grain_log_access(&owner.token, "example"));
        assert_eq!(prove().await.unwrap(), login_limit);
        let account_limit = DateTime::from_millis(owner.expires - 1000);
        users
            .update_one(
                doc! {"_id":"owner"},
                doc! {"$set":{"expires":account_limit}},
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(prove().await.unwrap(), account_limit.timestamp_millis());

        links
            .update_one(
                key.clone(),
                doc! {"$set":{"expires":DateTime::now().timestamp_millis()-1}},
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(prove().await, Err(Error::Unauthorized));
        links
            .update_one(key.clone(), doc! {"$set":{"expires":owner.expires}})
            .await
            .unwrap();
        users
            .update_one(
                doc! {"_id":"owner"},
                doc! {"$set":{"suspended":{"timestamp":DateTime::now()}}},
            )
            .await
            .unwrap();
        assert!(matches!(
            repo.authorized_grain_log(&owner.token, "example").await,
            Err(Error::Unauthorized)
        ));
        users.update_one(doc!{"_id":"owner"},doc!{"$unset":{"suspended":1},"$pull":{"services.resume.loginTokens":{"hashedToken":"current"}}}).await.unwrap();
        assert_eq!(prove().await, Err(Error::Unauthorized));
        users.update_one(doc!{"_id":"owner"},doc!{"$push":{"services.resume.loginTokens":{"hashedToken":"current","when":DateTime::from_millis(owner.issued)}}}).await.unwrap();
        assert_eq!(prove().await.unwrap(), account_limit.timestamp_millis());
        links.delete_one(key).await.unwrap();
        assert_eq!(prove().await, Err(Error::Unauthorized));
    }
}
