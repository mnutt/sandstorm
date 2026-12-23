//! Package projections and change-stream observations, independent of installer jobs.
use super::{
    error::storage_error,
    grain_policy::credential_in_organization,
    presentation::{at, string, truth},
    sessions::{session_key, Account},
    unavailable, Error, Repository,
};
use crate::read_model::{InstallCatalog, InstallPermissions, InstallUpdate, InstallationState};
use mongodb::bson::{doc, Bson, Document};
use std::{collections::HashMap, time::Duration};
use tokio::sync::broadcast;

pub(super) fn validate_package_id(id: &str) -> Result<(), Error> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(Error::Invalid("Invalid package ID."));
    }
    Ok(())
}
fn number(value: Option<&Bson>) -> Option<f64> {
    match value {
        Some(Bson::Int32(n)) => Some(f64::from(*n)),
        Some(Bson::Int64(n)) => Some(*n as f64),
        Some(Bson::Double(n)) if n.is_finite() => Some(*n),
        _ => None,
    }
}
// Match the installer's JavaScript String.slice display limits (UTF-16 units),
// rather than imposing a shorter UTF-8 byte limit on non-ASCII app names.
fn display_text(document: &Document, path: &str, limit: usize) -> String {
    String::from_utf16_lossy(
        &string(document, path)
            .encode_utf16()
            .take(limit)
            .collect::<Vec<_>>(),
    )
}
pub(super) fn http_url(value: &str) -> Result<String, Error> {
    let url = reqwest::Url::parse(value).map_err(|_| Error::Invalid("Invalid package URL."))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid("Invalid package URL."));
    }
    Ok(url.into())
}
impl Repository {
    async fn install_permissions(&self, account: &Account) -> Result<InstallPermissions, Error> {
        let user = &account.user;
        let is_account = string(user, "type") == "account";
        let demo = truth(user.get("expires"));
        let mut eligible = self.allow_uninvited || truth(user.get("signupKey"));
        if is_account && !demo && !eligible {
            if let Some(membership) = self
                .find("settings", doc! {"_id":"organizationMembership"})
                .await?
            {
                if let Some(membership) = membership.get("value").and_then(Bson::as_document) {
                    let ids: Vec<_> = user
                        .get_array("loginCredentials")
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Bson::as_document)
                        .map(|row| string(row, "id"))
                        .collect();
                    let credentials = self
                        .aggregate("users", vec![doc! {"$match":{"_id":{"$in":ids}}}])
                        .await?;
                    eligible = credentials
                        .iter()
                        .any(|credential| credential_in_organization(membership, credential));
                }
            }
        }
        let signed_up = is_account && !demo && eligible;
        let can_install = is_account && (demo || eligible);
        let upload_reason = if !signed_up {
            "Only invited, non-demo accounts can upload apps."
        } else if self.allow_uninvited
            && (string(user, "plan").is_empty() || string(user, "plan") == "free")
        {
            "Only paid accounts can upload custom apps on this server."
        } else {
            ""
        };
        Ok(InstallPermissions {
            can_install,
            can_upload: upload_reason.is_empty(),
            install_reason: if can_install { "" } else { "Your account needs an invitation before you can install apps. Ask the server administrator to grant you access." }.into(),
            upload_reason: upload_reason.into(),
        })
    }
    async fn install_url_setting(&self, id: &str) -> Result<String, Error> {
        let record = self.find("settings", doc! {"_id":id}).await?;
        let value = record
            .as_ref()
            .map(|row| string(row, "value"))
            .unwrap_or_default();
        http_url(if value.is_empty() {
            super::schema::DEFAULT_APP_SOURCE_URL
        } else {
            &value
        })
    }
    pub async fn install_catalog(&self, token: &str) -> Result<InstallCatalog, Error> {
        let account = self.authorize(token).await?;
        let permissions = self.install_permissions(&account).await?;
        let market_url = self.install_url_setting("appMarketUrl").await?;
        let index = self.install_url_setting("appIndexUrl").await?;
        let actions = self
            .aggregate(
                "userActions",
                vec![
                    doc! {"$match":{"userId":&account.account_id}},
                    doc! {"$project":{"appId":1,"appVersion":1}},
                ],
            )
            .await?;
        let mut versions = HashMap::<String, f64>::new();
        for action in actions {
            if let Some(version) = number(action.get("appVersion")) {
                versions
                    .entry(string(&action, "appId"))
                    .and_modify(|old| *old = old.max(version))
                    .or_insert(version);
            }
        }
        let rows = self
            .aggregate(
                "appIndex",
                vec![doc! {"$match":{"_id":{"$in":versions.keys().collect::<Vec<_>>()}}}],
            )
            .await?;
        let mut updates = Vec::new();
        for row in rows {
            if number(row.get("versionNumber"))
                .zip(versions.get(&string(&row, "_id")))
                .is_some_and(|(version, old)| version > *old)
            {
                let package_id = string(&row, "packageId");
                updates.push(InstallUpdate {
                    url: http_url(&format!(
                        "{}/packages/{package_id}",
                        index.trim_end_matches('/')
                    ))?,
                    package_id,
                    title: display_text(&row, "name", 256),
                    version: display_text(&row, "version", 256),
                });
            }
        }
        self.authorize(token).await?;
        Ok(InstallCatalog {
            permissions,
            market_url,
            updates,
        })
    }
    pub async fn installation_state(
        &self,
        token: &str,
        id: &str,
    ) -> Result<InstallationState, Error> {
        validate_package_id(id)?;
        let account = self.authorize(token).await?;
        let state = self.installation_for(&account, id).await?;
        self.authorize(token).await?;
        Ok(state)
    }
    async fn installation_for(
        &self,
        account: &Account,
        id: &str,
    ) -> Result<InstallationState, Error> {
        let permissions = self.install_permissions(account).await?;
        let package = self.db.collection::<Document>("packages")
            .find_one(doc! {"_id":id})
            .projection(doc! {"appId":1,"status":1,"progress":1,"error":1,"authorPgpKeyFingerprint":1,
                "manifest.appVersion":1,"manifest.appTitle.defaultText":1,"manifest.appMarketingVersion.defaultText":1,
                "manifest.metadata.shortDescription.defaultText":1,"manifest.metadata.icons.appGrid":1})
            .await.map_err(storage_error("installations.package"))?;
        let mut state = InstallationState {
            permissions,
            package_id: id.into(),
            status: "missing".into(),
            progress: 0.0,
            error: String::new(),
            app_id: String::new(),
            title: String::new(),
            description: String::new(),
            version: String::new(),
            fingerprint: String::new(),
            icon_src: String::new(),
            installed: false,
            newer_installed: false,
            older_grains: 0,
            newer_grains: 0,
        };
        if let Some(package) = package {
            state.status = string(&package, "status");
            state.app_id = string(&package, "appId");
            state.progress = number(package.get("progress")).unwrap_or(0.0);
            state.error = display_text(&package, "error", 1024);
            state.title = display_text(&package, "manifest.appTitle.defaultText", 256);
            state.description = display_text(
                &package,
                "manifest.metadata.shortDescription.defaultText",
                256,
            );
            state.version = display_text(&package, "manifest.appMarketingVersion.defaultText", 256);
            state.fingerprint = display_text(&package, "authorPgpKeyFingerprint", 256);
            if package.get_document("manifest").is_ok() {
                state.icon_src = self.package_icon(Some(&package), true);
            }
            let actions = self
                .aggregate(
                    "userActions",
                    vec![
                        doc! {"$match":{"userId":&account.account_id,"appId":&state.app_id}},
                        doc! {"$project":{"packageId":1,"appVersion":1,"_id":0}},
                    ],
                )
                .await?;
            state.installed = actions.iter().any(|row| string(row, "packageId") == id);
            let version = number(at(&package, "manifest.appVersion"));
            state.newer_installed = actions.iter().any(|row| {
                number(row.get("appVersion"))
                    .zip(version)
                    .is_some_and(|(a, b)| a > b)
            });
            if let Some(version) = version {
                let count = self.db.collection::<Document>("grains").count_documents(doc! {
                    "userId":&account.account_id,"appId":&state.app_id,"appVersion":{"$lte":version},"packageId":{"$ne":id}
                }).await.map_err(storage_error("installations.older_grains"))?;
                state.older_grains = count.try_into().unwrap_or(u32::MAX);
                if state.installed {
                    let newer = self.db.collection::<Document>("grains").count_documents(doc! {
                        "userId":&account.account_id,"appId":&state.app_id,"appVersion":{"$gt":version},"packageId":{"$ne":id}
                    }).await.map_err(storage_error("installations.newer_grains"))?;
                    state.newer_grains = newer.try_into().unwrap_or(u32::MAX);
                }
            }
        }
        Ok(state)
    }
    pub(crate) fn installation_watch(
        &self,
        token: &str,
        id: &str,
    ) -> Result<InstallationWatch, Error> {
        validate_package_id(id)?;
        Ok(InstallationWatch {
            key: session_key(token)?,
            id: id.into(),
            events: self.installation_events.subscribe(),
            previous: None,
        })
    }
}

#[derive(Clone)]
pub(super) enum InstallChange {
    All,
    Session(String),
    User(String),
    Package(String),
    AccountApp(String, String),
}

struct Dependencies {
    account: String,
    credentials: Vec<String>,
    app: String,
    expires: i64,
}

impl Dependencies {
    fn includes(&self, event: &InstallChange, key: &str, id: &str) -> bool {
        match event {
            InstallChange::All => true,
            InstallChange::Session(changed) => changed == key,
            InstallChange::Package(changed) => changed == id,
            InstallChange::User(user) => user == &self.account || self.credentials.contains(user),
            InstallChange::AccountApp(account, app) => account == &self.account && app == &self.app,
        }
    }
}

pub(crate) struct InstallationWatch {
    key: String,
    id: String,
    events: broadcast::Receiver<InstallChange>,
    previous: Option<Dependencies>,
}

impl InstallationWatch {
    pub(crate) async fn next(
        &mut self,
        repo: &Repository,
        after: Option<&InstallationState>,
    ) -> Result<InstallationState, Error> {
        loop {
            if let Some(previous) = &self.previous {
                let now = mongodb::bson::DateTime::now().timestamp_millis();
                let expiry = tokio::time::sleep(Duration::from_millis(
                    previous.expires.saturating_sub(now).max(0) as u64,
                ));
                tokio::pin!(expiry);
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut expiry => break,
                        change = self.events.recv() => match change {
                            Ok(event) if !previous.includes(&event, &self.key, &self.id) => continue,
                            Err(broadcast::error::RecvError::Closed) => return Err(unavailable()),
                            _ => break,
                        }
                    }
                }
            }
            self.previous = None;
            // Capture changes from before authority lookup, including changes to
            // the credential list or app ID that the first reads will discover.
            self.events = self.events.resubscribe();
            let before = *repo.installation_changes.borrow();
            if !before.ready {
                return Err(unavailable());
            }
            let account = repo.authorize_key(&self.key).await?;
            let state = repo.installation_for(&account, &self.id).await?;
            let current = repo.authorize_key(&self.key).await?;
            let deps = Dependencies {
                account: account.account_id,
                credentials: account
                    .user
                    .get_array("loginCredentials")
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Bson::as_document)
                    .map(|cred| string(cred, "id"))
                    .collect(),
                app: state.app_id.clone(),
                expires: current.expires,
            };
            let observed = *repo.installation_changes.borrow();
            if !observed.ready {
                return Err(unavailable());
            }
            if before.epoch != observed.epoch || deps.account != current.account_id {
                continue;
            }
            let invalidated = loop {
                match self.events.try_recv() {
                    Ok(event) if !deps.includes(&event, &self.key, &self.id) => continue,
                    Err(broadcast::error::TryRecvError::Empty) => break false,
                    Err(broadcast::error::TryRecvError::Closed) => return Err(unavailable()),
                    _ => break true,
                }
            };
            if !invalidated {
                self.previous = Some(deps);
                if after != Some(&state) {
                    return Ok(state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn idle_installation_skips_unrelated_reads_and_expires() {
        use crate::repository::test_replica::fixture;
        use mongodb::bson::DateTime;
        use tokio::time::timeout;

        let (_dir, _mongo, repo) = fixture().await;
        let db = &repo.db;
        let token = "e".repeat(64);
        let id = "a".repeat(32);
        let now = DateTime::now();
        let key = session_key(&token).unwrap();
        let sessions = db.collection::<Document>("rustShellLinkedSessions");
        sessions.insert_one(doc! {"_id":&key,"accountId":"owner","loginHash":"install","expires":now.timestamp_millis()+60_000}).await.unwrap();
        let users = db.collection::<Document>("users");
        users
            .insert_one(
                doc! {"_id":"owner","type":"account","signupKey":"invited","loginCredentials":[],
                "services":{"resume":{"loginTokens":[{"hashedToken":"install","when":now}]}}},
            )
            .await
            .unwrap();
        let packages = db.collection::<Document>("packages");
        packages
            .insert_one(doc! {"_id":&id,"appId":"app","status":"ready","manifest":{"appVersion":1}})
            .await
            .unwrap();
        let mut tls = repo.tls_changes.subscribe();
        tls.wait_for(|s| s.ready).await.unwrap();
        let settings = db.collection::<Document>("settings");
        let barrier = async |tls: &mut tokio::sync::watch::Receiver<super::super::Observation>| {
            settings
                .update_one(doc! {"_id":"tlsKeys"}, doc! {"$inc":{"sequence":1}})
                .upsert(true)
                .await
                .unwrap();
            timeout(Duration::from_secs(5), tls.changed())
                .await
                .unwrap()
                .unwrap();
        };
        barrier(&mut tls).await;
        let mut cursor = repo.installation_watch(&token, &id).unwrap();
        let first = cursor.next(&repo, None).await.unwrap();
        let reads = doc! {"$or":[
            {"command.find":{"$in":["packages","users","rustShellLinkedSessions"]}},
            {"command.aggregate":{"$in":["grains","userActions"]}}
        ]};
        db.run_command(doc! {"profile":2,"filter":reads.clone()})
            .await
            .unwrap();

        users.insert_one(doc! {"_id":"other"}).await.unwrap();
        packages.insert_one(doc! {"_id":"other"}).await.unwrap();
        db.collection::<Document>("grains")
            .insert_one(doc! {"_id":"g","userId":"owner","appId":"other"})
            .await
            .unwrap();
        barrier(&mut tls).await;

        assert!(timeout(
            Duration::from_millis(1200),
            cursor.next(&repo, Some(&first))
        )
        .await
        .is_err());
        assert_eq!(
            db.collection::<Document>("system.profile")
                .count_documents(reads)
                .await
                .unwrap(),
            0
        );
        // Deliver a relevant change during callback delivery, then let the
        // shortened session expire without another database write.
        packages
            .update_one(doc! {"_id":&id}, doc! {"$set":{"status":"unpack"}})
            .await
            .unwrap();
        let changed = timeout(Duration::from_secs(5), cursor.next(&repo, Some(&first)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(changed.status, "unpack");
        sessions
            .update_one(
                doc! {"_id":&key},
                doc! {"$set":{"expires":DateTime::now().timestamp_millis()+400}},
            )
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(5), cursor.next(&repo, Some(&changed)))
                .await
                .unwrap()
                .unwrap_err(),
            Error::Unauthorized
        );
    }

    #[test]
    fn display_limits_match_javascript_without_shortening_unicode_names() {
        let title = "é".repeat(256);
        assert_eq!(display_text(&doc! {"title":&title}, "title", 256), title);
        let title = "🌀".repeat(128);
        assert_eq!(display_text(&doc! {"title":&title}, "title", 256), title);
    }
}
