//! The claim competes with cancellation on the account document. Each removed grain
//! leaves a durable backend job in the same transaction as its metadata cleanup.
use super::{
    account_settings::{account_emails, credential_ids},
    app_updates::finish,
    error::storage_error,
    presentation::{string, truth},
    records::GrainDeletionRecord,
    token_hash, Error, Repository,
};
use crate::{
    account_purge::{DeletionMail, GrainProgress},
    domain::MailSettings,
};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    options::ReadConcern,
    ClientSession,
};
use std::collections::BTreeSet;

pub(super) const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

fn eligible(now: DateTime) -> Document {
    doc! {
        "loginCredentials": {"$type":"array"},
        "suspended.willDelete": true,
        "suspended.timestamp": {"$lt": DateTime::from_millis(now.timestamp_millis().saturating_sub(WEEK_MS))},
    }
}

fn claimed(id: &str) -> Document {
    doc! {"_id":id, "loginCredentials":{"$type":"array"}, "suspended.purging":true}
}

fn db_error(e: mongodb::error::Error) -> Error {
    storage_error("account_purge")(e)
}

impl Repository {
    pub(crate) async fn claim_due_accounts(&self) -> Result<Vec<String>, Error> {
        let users = self.db.collection::<Document>("users");
        let mut due = eligible(DateTime::now());
        due.insert("suspended.purging", doc! {"$ne":true});
        users
            .update_many(due, doc! {"$set":{"suspended.purging":true}})
            .await
            .map_err(db_error)?;
        let mut cursor = users
            .find(doc! {"suspended.purging":true,"loginCredentials":{"$type":"array"}})
            .projection(doc! {"_id":1})
            .await
            .map_err(db_error)?;
        let mut ids = Vec::new();
        while let Some(row) = cursor.try_next().await.map_err(db_error)? {
            ids.push(
                row.get_str("_id")
                    .map_err(|_| Error::Invalid("Invalid account ID."))?
                    .to_owned(),
            );
        }
        Ok(ids)
    }

    async fn purge_transaction(&self) -> Result<ClientSession, Error> {
        let mut tx = self.db.client().start_session().await.map_err(db_error)?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(db_error)?;
        Ok(tx)
    }

    pub(crate) async fn purge_next_grain(&self, owner: &str) -> Result<GrainProgress, Error> {
        let mut tx = self.purge_transaction().await?;
        let outcome = self.queue_owned_grain(owner, &mut tx).await;
        finish(&mut tx, outcome).await
    }

    async fn queue_owned_grain(
        &self,
        owner: &str,
        tx: &mut ClientSession,
    ) -> Result<GrainProgress, Error> {
        let users = self.db.collection::<Document>("users");
        let Some(user) = users
            .find_one(claimed(owner))
            .projection(doc! {"experiments":1})
            .session(&mut *tx)
            .await
            .map_err(db_error)?
        else {
            return Ok(GrainProgress::Gone);
        };
        let pending = self
            .db
            .collection::<GrainDeletionRecord>("rustShellPendingGrainDeletes");
        let Some(grain) = self
            .db
            .collection::<Document>("grains")
            .find_one_and_delete(doc! {"userId":owner})
            .session(&mut *tx)
            .await
            .map_err(db_error)?
        else {
            return Ok(
                if pending
                    .find_one(doc! {"ownerId":owner})
                    .session(tx)
                    .await
                    .map_err(db_error)?
                    .is_some()
                {
                    GrainProgress::Waiting
                } else {
                    GrainProgress::Ready
                },
            );
        };
        let id = grain
            .get_str("_id")
            .map_err(|_| Error::Invalid("Invalid grain ID."))?;
        let jobs = self.db.collection::<Document>("scheduledJobs");
        let mut cursor = jobs
            .find(doc! {"grainId":id})
            .projection(doc! {"callback":1})
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        let mut callbacks = Vec::new();
        while let Some(job) = cursor.next(&mut *tx).await.transpose().map_err(db_error)? {
            if let Ok(callback) = job.get_str("callback") {
                callbacks.push(token_hash(callback));
            }
        }
        self.remove_tokens(
            doc! {"$or":[
                {"grainId":id,"owner":{"$exists":false}},
                {"grainId":id,"owner":{"webkey":Bson::Null}},
                {"owner.grain.grainId":id},
                {"_id":{"$in":callbacks}}
            ]},
            tx,
        )
        .await?;
        for name in ["activitySubscriptions", "sessions", "scheduledJobs"] {
            self.db
                .collection::<Document>(name)
                .delete_many(doc! {"grainId":id})
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        if let Some(last_used) = grain.get("lastUsed").filter(|value| truth(Some(value))) {
            let mut stats = doc! {"_id":ObjectId::new().to_hex(),"type":"grain",
            "lastActive":last_used.clone(),"appId":string(&grain,"appId")};
            if let Some(experiments) = user.get("experiments") {
                stats.insert("experiments", experiments.clone());
            }
            self.db
                .collection::<Document>("deleteStats")
                .insert_one(stats)
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        self.db
            .collection::<Document>("packages")
            .update_many(
                doc! {"appId":string(&grain,"appId"),"status":"ready"},
                doc! {"$set":{"shouldCleanup":true}},
            )
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        let size = match grain.get("size") {
            Some(Bson::Int32(n)) if *n > 0 => Some(Bson::Int32(-n)),
            Some(Bson::Int64(n)) if *n > 0 => Some(Bson::Int64(-n)),
            Some(Bson::Double(n)) if n.is_finite() && *n > 0.0 => Some(Bson::Double(-n)),
            _ => None,
        };
        if let Some(size) = size {
            users
                .update_one(claimed(owner), doc! {"$inc":{"storageUsage":size}})
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        pending
            .insert_one(GrainDeletionRecord {
                id: id.into(),
                owner_id: owner.into(),
                created: DateTime::now(),
            })
            .session(tx)
            .await
            .map_err(db_error)?;
        Ok(GrainProgress::Queued)
    }

    // Called only after deleteUser succeeds. A failure rolls back the whole
    // finalization, leaving the claim available for replay after restart.
    pub(crate) async fn finish_account_purge(&self, id: &str) -> Result<(), Error> {
        let mut tx = self.purge_transaction().await?;
        let outcome = self.remove_claimed_account(id, &mut tx).await;
        finish(&mut tx, outcome).await
    }

    async fn remove_claimed_account(&self, id: &str, tx: &mut ClientSession) -> Result<(), Error> {
        let users = self.db.collection::<Document>("users");
        let Some(user) = users
            .find_one_and_delete(claimed(id))
            .session(&mut *tx)
            .await
            .map_err(db_error)?
        else {
            return Ok(());
        };
        for (name, query) in [
            ("grains", doc! {"userId":id}),
            ("rustShellPendingGrainDeletes", doc! {"ownerId":id}),
        ] {
            if self
                .db
                .collection::<Document>(name)
                .find_one(query)
                .session(&mut *tx)
                .await
                .map_err(db_error)?
                .is_some()
            {
                return Err(Error::Invalid("Account grain deletion is still pending."));
            }
        }
        self.remove_tokens(doc! {"owner.user.accountId":id}, tx)
            .await?;
        // The grain worker may have checked package retention while the account
        // still had installed app actions. Recheck those packages after commit.
        let packages = self
            .db
            .collection::<Document>("userActions")
            .distinct("packageId", doc! {"userId":id})
            .session(&mut *tx)
            .await
            .map_err(db_error)?;
        if !packages.is_empty() {
            self.db
                .collection::<Document>("packages")
                .update_many(
                    doc! {"_id":{"$in":packages},"status":"ready"},
                    doc! {"$set":{"shouldCleanup":true}},
                )
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        for (name, query) in [
            ("userActions", doc! {"userId":id}),
            ("notifications", doc! {"userId":id}),
            ("sessions", doc! {"userId":id}),
            ("activitySubscriptions", doc! {"accountId":id}),
            ("rustShellLinkedSessions", doc! {"accountId":id}),
            ("rustShellLoginGrants", doc! {"accountId":id}),
            ("contacts", doc! {"$or":[{"ownerId":id},{"accountId":id}]}),
        ] {
            self.db
                .collection::<Document>(name)
                .delete_many(query)
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        let ids: BTreeSet<_> = credential_ids(&user, "loginCredentials")
            .into_iter()
            .chain(credential_ids(&user, "nonloginCredentials"))
            .collect();
        for credential in ids {
            // Serialize with credential linking and with simultaneous deletions of
            // the other owners of a shared credential, even when we keep it.
            let selector = doc! {"_id":&credential,"loginCredentials":{"$exists":false},"type":{"$ne":"account"}};
            users
                .update_one(selector.clone(), doc! {"$inc":{"rustShellWriteRevision":1}})
                .session(&mut *tx)
                .await
                .map_err(db_error)?;
            if users.find_one(doc! {"$or":[{"loginCredentials.id":&credential},{"nonloginCredentials.id":&credential}]})
                .projection(doc! {"_id":1}).session(&mut *tx).await.map_err(db_error)?.is_none() {
                users.delete_one(selector).session(&mut *tx).await.map_err(db_error)?;
            }
        }
        Ok(())
    }

    async fn deletion_email_address(
        &self,
        account: &Document,
        ldap: &str,
        tx: &mut ClientSession,
    ) -> Result<Option<String>, Error> {
        let credentials = self.ordered_credentials(account, tx).await?;
        Ok(
            account_emails(&credentials, &string(account, "primaryEmail"), ldap)
                .into_iter()
                .find(|e| e.primary)
                .map(|e| e.email),
        )
    }

    pub(crate) async fn deletion_mail(
        &self,
        target: &str,
        admin: &str,
    ) -> Result<(MailSettings, DeletionMail), Error> {
        let mut tx = self.db.client().start_session().await.map_err(db_error)?;
        let settings = self.mail_settings(&mut tx).await?;
        let ldap = self
            .authentication_settings(&mut tx, false)
            .await?
            .ldap_email_field;
        let users = self.db.collection::<Document>("users");
        let account = users
            .find_one(doc! {"_id":target})
            .await
            .map_err(db_error)?
            .ok_or(Error::NotFound)?;
        let target_name = self
            .deletion_email_address(&account, &ldap, &mut tx)
            .await?
            .unwrap_or_else(|| format!("userId={target}"));
        let initiator = users
            .find_one(doc! {"_id":admin})
            .await
            .map_err(db_error)?
            .ok_or(Error::NotFound)?;
        let mut admins = users.find(doc! {"isAdmin":true}).await.map_err(db_error)?;
        let mut recipients = Vec::new();
        while let Some(account) = admins.try_next().await.map_err(db_error)? {
            match self.deletion_email_address(&account, &ldap, &mut tx).await {
                Ok(Some(email)) => recipients.push(email),
                Ok(None) => eprintln!(
                    "No deletion email address for admin {}",
                    string(&account, "_id")
                ),
                Err(e) => eprintln!("Could not resolve admin deletion email address: {e}"),
            }
        }
        Ok((
            settings,
            DeletionMail {
                target_name,
                admin_name: string(&initiator, "profile.name"),
                recipients,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        process::{Child, Command, Stdio},
        time::Duration,
    };

    struct Fixture(Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // Own a fresh replica set. Never accept a connection string to an existing installation.
    async fn fixture() -> (tempfile::TempDir, Fixture, std::sync::Arc<Repository>) {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let process = Fixture(
            Command::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../build/dev/bundle/bin/mongod7"
            ))
            .args([
                "--replSet",
                "purge",
                "--bind_ip",
                "127.0.0.1",
                "--nounixsocket",
                "--port",
                &port.to_string(),
                "--dbpath",
            ])
            .arg(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        );
        let host = format!("127.0.0.1:{port}");
        let client = mongodb::Client::with_uri_str(format!(
            "mongodb://{host}/?directConnection=true&serverSelectionTimeoutMS=1000"
        ))
        .await
        .unwrap();
        let admin = client.database("admin");
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(status) = admin.run_command(doc! {"serverStatus":1}).await {
                    assert_eq!(
                        status.get("pid").and_then(|v| {
                            mongodb::bson::deserialize_from_bson::<u32>(v.clone()).ok()
                        }),
                        Some(process.0.id())
                    );
                    break;
                }
            }
            admin
                .run_command(
                    doc! {"replSetInitiate":{"_id":"purge","members":[{"_id":0,"host":&host}]}},
                )
                .await
                .unwrap();
            while !admin
                .run_command(doc! {"hello":1})
                .await
                .unwrap()
                .get_bool("isWritablePrimary")
                .unwrap_or(false)
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let repo = Repository::connect(
            &format!("mongodb://{host}/fixture?replicaSet=purge"),
            "https://example.org",
            "*.example.org",
            false,
            false,
        )
        .await
        .unwrap();
        (dir, process, repo)
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn scheduling_projects_deadline_and_claim_blocks_cancellation() {
        use crate::shell_capnp::AccountStateChange::{Activate, ScheduleDeletion};
        let (_dir, _process, repo) = fixture().await;
        let now = DateTime::now();
        let cookie = super::super::hash("operator-session");
        let users = repo.db.collection::<Document>("users");
        users
            .insert_many([
                doc! {"_id":"operator","type":"account","isAdmin":true,"loginCredentials":[],
                "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
                doc! {"_id":"subject","type":"account","isAdmin":true,"loginCredentials":[]},
            ])
            .await
            .unwrap();
        repo.db.collection::<Document>("rustShellLinkedSessions").insert_one(doc! {
            "_id":super::super::hash(&cookie),"accountId":"operator","loginHash":"login",
            "expires":now.timestamp_millis()+3600000
        }).await.unwrap();
        let requirement = doc! {"requirements":[{"userIsAdmin":"subject"}]};
        assert!(repo.network_deadline(&requirement).await.is_ok());
        let schedule =
            || repo.change_user_state(&cookie, "subject", Activate, ScheduleDeletion);
        let cancel =
            || repo.change_user_state(&cookie, "subject", ScheduleDeletion, Activate);
        let (row, _) = schedule().await.unwrap();
        assert!(row.suspended && row.deletion_pending && !row.purging);
        assert_eq!(row.suspension_initiator, "operator");
        let deadline = DateTime::parse_rfc3339_str(&row.deletion_eligible_at)
            .unwrap()
            .timestamp_millis();
        assert!(
            (now.timestamp_millis()..=DateTime::now().timestamp_millis())
                .contains(&(deadline - WEEK_MS))
        );
        assert!(repo.network_deadline(&requirement).await.is_err());
        let (active, _) = cancel().await.unwrap();
        assert!(active.deletion_eligible_at.is_empty() && active.suspension_initiator.is_empty());
        assert!(repo.network_deadline(&requirement).await.is_ok());
        schedule().await.unwrap();
        users
            .update_one(
                doc! {"_id":"subject"},
                doc! {"$set":{"suspended.timestamp":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        assert_eq!(repo.claim_due_accounts().await.unwrap(), ["subject"]);
        assert!(
            repo.read_user(&cookie, "subject")
                .await
                .unwrap()
                .purging
        );
        assert!(cancel().await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn purge_keeps_backend_work_and_shared_credentials_until_safe() {
        let (dir, _process, repo) = fixture().await;
        let offline_backend = crate::backend::Backend::new(dir.path().join("absent.sock"));
        let users = repo.db.collection::<Document>("users");
        let old = DateTime::from_millis(0);
        let suspended = doc! {"willDelete":true,"timestamp":old};
        users.insert_many([
            doc! {"_id":"doomed","loginCredentials":[{"id":"login"}],"nonloginCredentials":[{"id":"shared"},{"id":"private"}],"suspended":&suspended},
            doc! {"_id":"other","loginCredentials":[{"id":"shared"}],"isAdmin":true,"profile":{"name":"Alice"}},
            doc! {"_id":"login","services":{"email":{"email":"doomed@example.org"}}},
            doc! {"_id":"private","suspended":&suspended},
            doc! {"_id":"shared","services":{"email":{"email":"admin@example.org"}}},
            doc! {"_id":"fresh","loginCredentials":[],"suspended":{"willDelete":true,"timestamp":DateTime::now()}},
            doc! {"_id":"suspended","loginCredentials":[],"suspended":{"timestamp":old}},
            doc! {"_id":"cancelled","loginCredentials":[]},
        ]).await.unwrap();
        // Equality at exactly seven days is still inside the cooling-off interval.
        assert_eq!(
            users
                .count_documents(eligible(DateTime::from_millis(604_800_000)))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            users
                .count_documents(eligible(DateTime::from_millis(604_800_001)))
                .await
                .unwrap(),
            1
        );
        let (_, mail) = repo.deletion_mail("doomed", "other").await.unwrap();
        assert_eq!(mail.target_name, "doomed@example.org");
        assert_eq!(mail.admin_name, "Alice");
        assert_eq!(mail.recipients, ["admin@example.org"]);
        assert_eq!(repo.claim_due_accounts().await.unwrap(), ["doomed"]);
        let grains = repo.db.collection::<Document>("grains");
        grains
            .insert_many([
                doc! {"_id":"mine","userId":"doomed","appId":"app","lastUsed":old},
                doc! {"_id":"theirs","userId":"other","appId":"app"},
            ])
            .await
            .unwrap();
        let tokens = repo.db.collection::<Document>("apiTokens");
        tokens
            .insert_many([
                doc! {"_id":"mine","owner":{"user":{"accountId":"doomed"}}},
                doc! {"_id":"keep","grainId":"theirs","owner":{"user":{"accountId":"other"}}},
                doc! {"_id":"webkey","grainId":"mine","owner":{"webkey":null},"hasApiHost":true},
            ])
            .await
            .unwrap();
        repo.db
            .collection::<Document>("apiHosts")
            .insert_one(doc! {"hash2":token_hash("webkey")})
            .await
            .unwrap();
        assert_eq!(
            repo.purge_next_grain("cancelled").await.unwrap(),
            GrainProgress::Gone
        );
        assert_eq!(
            repo.purge_next_grain("doomed").await.unwrap(),
            GrainProgress::Queued
        );
        assert_eq!(
            repo.purge_next_grain("doomed").await.unwrap(),
            GrainProgress::Waiting
        );
        assert!(repo.finish_account_purge("doomed").await.is_err());
        assert_eq!(repo.claim_due_accounts().await.unwrap(), ["doomed"]);
        let jobs = repo.pending_grain_deletes().await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            (&jobs[0].owner_id[..], &jobs[0].grain_id[..]),
            ("doomed", "mine")
        );
        assert_eq!(
            repo.db
                .collection::<Document>("apiHosts")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            repo.db
                .collection::<Document>("deleteStats")
                .count_documents(doc! {"appId":"app"})
                .await
                .unwrap(),
            1
        );
        assert!(
            crate::cleanup::delete_grain(&repo, &offline_backend, &jobs[0])
                .await
                .is_err()
        );
        assert_eq!(repo.pending_grain_deletes().await.unwrap().len(), 1);
        repo.finish_grain_delete(&jobs[0]).await.unwrap();
        assert_eq!(
            repo.purge_next_grain("doomed").await.unwrap(),
            GrainProgress::Ready
        );
        assert!(
            crate::account_purge::purge(&repo, &offline_backend, "doomed")
                .await
                .is_err()
        );
        assert_eq!(repo.claim_due_accounts().await.unwrap(), ["doomed"]);
        repo.finish_account_purge("doomed").await.unwrap();
        repo.finish_account_purge("doomed").await.unwrap();
        assert_eq!(
            users
                .count_documents(
                    doc! {"_id":{"$in":["other","shared","fresh","cancelled","suspended"]}}
                )
                .await
                .unwrap(),
            5
        );
        assert_eq!(users.count_documents(doc! {}).await.unwrap(), 5);
        assert_eq!(
            grains
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .get_str("_id")
                .unwrap(),
            "theirs"
        );
        assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 1);
        assert!(tokens
            .find_one(doc! {"_id":"keep"})
            .await
            .unwrap()
            .is_some());
    }
}
