use super::error::storage_error;
use super::presentation::*;
use super::sessions::Account;
use super::*;
use crate::read_model::Entry;
use mongodb::bson::Bson;
use std::collections::HashMap;

/// Keep the receiver across observer callbacks so writes during delivery are
/// retained, and acknowledging a callback alone never triggers another read.
pub(crate) struct ProjectionWatch {
    changes: watch::Receiver<Observation>,
    expires: Option<i64>,
    follows_notices: bool,
    notices: Option<observation::KeySubscription>,
}

impl ProjectionWatch {
    fn new(changes: &watch::Sender<Observation>, follows_notices: bool) -> Self {
        Self {
            changes: changes.subscribe(),
            expires: None,
            follows_notices,
            notices: None,
        }
    }

    async fn read<T>(
        &mut self,
        repo: &Repository,
        token: &str,
        project: impl AsyncFn(&Repository, &Account, Observation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if let Some(expires) = self.expires {
            let now = mongodb::bson::DateTime::now().timestamp_millis();
            let remaining = Duration::from_millis(expires.saturating_sub(now).max(0) as u64);
            tokio::select! {
                changed = self.changes.changed() => changed.map_err(|_| unavailable())?,
                _ = async {
                    if let Some(sub) = &mut self.notices {
                        sub.changes.changed().await.expect("subscription owns its sender");
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
                _ = tokio::time::sleep(remaining) => {}
            }
        }
        loop {
            let before = *self.changes.borrow_and_update();
            if !before.ready {
                return Err(unavailable());
            }
            let account = repo.authorize(token).await?;
            if self.follows_notices
                && self
                    .notices
                    .as_ref()
                    .is_none_or(|sub| sub.key != account.account_id)
            {
                self.notices = Some(repo.account_notices.subscribe(&account.account_id));
            }
            if let Some(sub) = &mut self.notices {
                sub.changes.borrow_and_update();
            }
            let value = project(repo, &account, before).await?;
            let current = repo.authorize(token).await?;
            let observed = *self.changes.borrow();
            if !observed.ready {
                return Err(unavailable());
            }
            if before.epoch == observed.epoch && account.account_id == current.account_id {
                self.expires = Some(current.expires);
                return Ok(value);
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn snapshot(
        &mut self,
        repo: &Repository,
        token: &str,
        after: Option<&str>,
        pages: Pages,
        query: Option<&GrainQuery>,
    ) -> Result<Snapshot, Error> {
        loop {
            let value = self
                .read(repo, token, async |repo, account, _| {
                    repo.snapshot(account, pages, query).await
                })
                .await?;
            if after != Some(value.version.as_str()) {
                return Ok(value);
            }
        }
    }

    pub(crate) async fn grains(
        &mut self,
        repo: &Repository,
        token: &str,
        page: u32,
        query: &GrainQuery,
    ) -> Result<(Vec<crate::read_model::Grain>, bool), Error> {
        self.read(repo, token, async |repo, account, _| {
            repo.grains(&account.account_id, page, Some(query)).await
        })
        .await
    }

    pub(crate) async fn notifications(
        &mut self,
        repo: &Repository,
        token: &str,
        page: u32,
    ) -> Result<(Vec<Entry>, u32), Error> {
        self.read(repo, token, async |repo, account, _| {
            let mut session = repo.notification_snapshot().await?;
            repo.notification_page(&account.account_id, page, &mut session)
                .await
        })
        .await
    }
}

/// The native browser subscribes to notification rows separately. A bell-only
/// wake can reuse the account menu while the material projection is current.
pub(crate) struct RootWatch {
    cursor: ProjectionWatch,
    cached: Option<CachedMenu>,
}

struct CachedMenu {
    account: String,
    observed: Observation,
    snapshot: Snapshot,
}

impl RootWatch {
    pub(crate) async fn root_snapshot(
        &mut self,
        repo: &Repository,
        token: &str,
        after: Option<&str>,
    ) -> Result<Snapshot, Error> {
        loop {
            let cached = &self.cached;
            let (menu, unread) = self
                .cursor
                .read(repo, token, async |repo, account, observed| {
                    let current = cached.as_ref().is_some_and(|menu| {
                        menu.account == account.account_id
                            && menu.observed.epoch == observed.epoch
                            && menu.observed.menu_revision == observed.menu_revision
                    });
                    let mut session = repo.notification_snapshot().await?;
                    let unread = repo.has_unread(&account.account_id, &mut session).await?;
                    let menu = if current {
                        None
                    } else {
                        Some(CachedMenu {
                            account: account.account_id.clone(),
                            observed,
                            snapshot: repo.menu_snapshot(account, Pages::default(), None).await?,
                        })
                    };
                    Ok((menu, unread))
                })
                .await?;
            if let Some(menu) = menu {
                self.cached = Some(menu);
            } else if self.cached.as_ref().is_some_and(|menu| {
                menu.observed.menu_revision != self.cursor.changes.borrow().menu_revision
            }) {
                // A menu invalidation arrived during the badge lookup. The cursor
                // retains this wake, so refresh before publishing the cached menu.
                continue;
            }
            let snapshot = &mut self.cached.as_mut().expect("menu initialized").snapshot;
            if snapshot.version.is_empty() || snapshot.has_unread != unread {
                snapshot.has_unread = unread;
                version_snapshot(snapshot)?;
            }
            if after != Some(&snapshot.version) {
                return Ok(snapshot.clone());
            }
        }
    }
}

fn version_snapshot(snapshot: &mut Snapshot) -> Result<(), Error> {
    snapshot.version.clear();
    snapshot.version = hash(&serde_json::to_string(snapshot).map_err(|_| unavailable())?);
    Ok(())
}

impl Repository {
    pub(crate) fn root_watch(&self) -> RootWatch {
        RootWatch {
            cursor: self.shell_watch(),
            cached: None,
        }
    }

    pub(crate) fn shell_watch(&self) -> ProjectionWatch {
        ProjectionWatch::new(&self.changes, true)
    }

    pub(crate) fn grain_list_watch(&self) -> ProjectionWatch {
        ProjectionWatch::new(&self.grain_list_changes, false)
    }

    pub(crate) fn notification_list_watch(&self) -> ProjectionWatch {
        ProjectionWatch::new(&self.notification_list_changes, true)
    }

    #[cfg(test)]
    pub(super) async fn snapshot(
        &self,
        account: &Account,
        pages: Pages,
        query: Option<&GrainQuery>,
    ) -> Result<Snapshot, Error> {
        let mut session = self.notification_snapshot().await?;
        let (entries, total) = self
            .notification_page(&account.account_id, pages.notifications, &mut session)
            .await?;
        let unread = self.has_unread(&account.account_id, &mut session).await?;
        let mut snapshot = self.menu_snapshot(account, pages, query).await?;
        snapshot.entries = entries;
        snapshot.total = total;
        snapshot.has_unread = unread;
        version_snapshot(&mut snapshot)?;
        Ok(snapshot)
    }

    async fn has_unread(
        &self,
        account: &str,
        session: &mut mongodb::ClientSession,
    ) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<Document>("notifications")
            .find_one(doc! {"userId":account,"isUnread":true})
            .projection(doc! {"_id":1})
            .session(session)
            .await
            .map_err(storage_error("notifications.unread"))?
            .is_some())
    }

    async fn menu_snapshot(
        &self,
        account: &Account,
        pages: Pages,
        query: Option<&GrainQuery>,
    ) -> Result<Snapshot, Error> {
        let grain_page = pages.grains;
        let (grains, grains_limited) = self.grains(&account.account_id, grain_page, query).await?;
        // Hash the account's material app projection, never a global DB revision.
        // Other users' writes must not reveal their activity in our app version.
        let apps = self.apps(&account.account_id, None, "").await?;
        Ok(Snapshot {
            is_admin: account.user.get_bool("isAdmin").unwrap_or(false),
            account_picture_url: account.picture.clone(),
            profile_version: self.profile_projection(&account.user).version,
            apps_version: hash(&serde_json::to_string(&apps).map_err(|_| unavailable())?),
            entries: Vec::new(),
            total: 0,
            has_unread: false,
            notification_page: pages.notifications,
            grain_page,
            grains,
            grains_limited,
            version: String::new(),
        })
    }

    async fn notification_snapshot(&self) -> Result<mongodb::ClientSession, Error> {
        self.db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("notifications.snapshot"))
    }

    async fn notification_documents(
        &self,
        collection: &str,
        pipeline: Vec<Document>,
        session: &mut mongodb::ClientSession,
    ) -> Result<Vec<Document>, Error> {
        self.db
            .collection::<Document>(collection)
            .aggregate(pipeline)
            .session(&mut *session)
            .await
            .map_err(storage_error("notifications.page"))?
            .stream(session)
            .try_collect()
            .await
            .map_err(storage_error("notifications.page"))
    }

    async fn notification_page(
        &self,
        account_id: &str,
        notification_page: u32,
        session: &mut mongodb::ClientSession,
    ) -> Result<(Vec<Entry>, u32), Error> {
        let notes = self.db.collection::<Document>("notifications");
        let rows = self
            .notification_documents(
                "notifications",
                vec![
                    doc! {"$match":{"userId":account_id}},
                    doc! {"$sort":{"timestamp":-1,"_id":1}},
                    doc! {"$skip":i64::from(notification_page)*100},
                    doc! {"$limit":100},
                ],
                session,
            )
            .await?;
        let senders: Vec<_> = rows
            .iter()
            .map(|row| string(row, "initiatingAccount"))
            .filter(|id| !id.is_empty())
            .collect();
        let grains: Vec<_> = rows
            .iter()
            .map(|row| string(row, "grainId"))
            .filter(|id| !id.is_empty())
            .collect();
        let users = if senders.is_empty() {
            Vec::new()
        } else {
            self.notification_documents(
                "users",
                vec![
                    doc! {"$match":{"_id":{"$in":senders}}},
                    doc! {"$project":{"profile.name":1,"profile.picture":1,"profile.identicon":1}},
                ],
                session,
            )
            .await?
        };
        let users: HashMap<_, _> = users
            .into_iter()
            .map(|user| (string(&user, "_id"), user))
            .collect();
        let owned = if grains.is_empty() {
            Vec::new()
        } else {
            self.notification_documents(
                "grains",
                vec![
                    doc! {"$match":{"_id":{"$in":&grains},"userId":account_id}},
                    doc! {"$project":{"title":1}},
                ],
                session,
            )
            .await?
        };
        let mut titles: HashMap<_, _> = owned
            .into_iter()
            .map(|grain| (string(&grain, "_id"), string(&grain, "title")))
            .collect();
        // Keep the same first-token rule as the legacy projection, and never
        // resolve another account's shared title.
        let shared_ids: Vec<_> = grains
            .into_iter()
            .filter(|id| !titles.contains_key(id))
            .collect();
        let shared = if shared_ids.is_empty() {
            Vec::new()
        } else {
            self.notification_documents("apiTokens",vec![
            doc! {"$match":{"grainId":{"$in":shared_ids},"owner.user.accountId":account_id,"owner.user.denormalizedGrainMetadata":{"$exists":true},"revoked":{"$ne":true}}},
            doc! {"$sort":{"created":1,"_id":1}},
            doc! {"$group":{"_id":"$grainId","owner":{"$first":"$owner.user"}}},
        ], session).await?
        };
        for token in shared {
            if let Ok(owner) = token.get_document("owner") {
                titles
                    .entry(string(&token, "_id"))
                    .or_insert_with(|| shared_title(owner));
            }
        }
        let entries = rows
            .iter()
            .map(|row| self.notification(row, &users, &titles))
            .collect::<Result<Vec<_>, _>>()?;
        let notification_filter = doc! {"userId":account_id};
        let total = notes
            .count_documents(notification_filter)
            .session(session)
            .await
            .map_err(storage_error("snapshot.snapshot"))?;
        Ok((entries, total.try_into().unwrap_or(u32::MAX)))
    }

    fn notification(
        &self,
        row: &Document,
        users: &HashMap<String, Document>,
        titles: &HashMap<String, String>,
    ) -> Result<Entry, Error> {
        let mut title = "Notification".to_owned();
        let mut body = string(row, "text.defaultText");
        let mut path = "/".to_owned();
        let mut sender = String::new();
        let mut picture = String::new();
        let mut native = String::new();
        let mut action = "";
        let sender_id = string(row, "initiatingAccount");
        if !sender_id.is_empty() {
            if let Some(user) = users.get(&sender_id) {
                sender = string(user, "profile.name");
                picture = self.picture(user);
            }
        } else if truth(at(row, "initiatorAnonymous")) {
            sender = "Anonymous user".into();
        }
        let grain_id = string(row, "grainId");
        if !grain_id.is_empty() {
            let name = titles.get(&grain_id).cloned().unwrap_or_default();
            title = if name.is_empty() {
                "Grain activity".into()
            } else {
                name
            };
            if truth(at(row, "ongoing")) && body.is_empty() {
                body = "This grain has an ongoing activity.".into();
            }
            if let Some(count) = millis(at(row, "count")).filter(|n| *n > 1) {
                body.push_str(&format!(" ({count} events)"));
            }
            native = grain_notification_path(&self.main_url, &grain_id, &string(row, "path"));
            if !native.is_empty() {
                path.clone_from(&native);
            }
        } else if let Some(updates) = at(row, "appUpdates").and_then(Bson::as_document) {
            title = "App updates available".into();
            body = updates
                .values()
                .filter_map(Bson::as_document)
                .map(|a| {
                    let name = string(a, "name");
                    if !name.is_empty() {
                        name
                    } else {
                        let name = string(a, "appTitle.defaultText");
                        if name.is_empty() {
                            "App update".into()
                        } else {
                            name
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            path = "/apps".into();
            native = "/install".into();
        } else if at(row, "admin").is_some() {
            title = "Administration".into();
            let stats = string(row, "admin.type") == "reportStats";
            body = if stats {
                "Choose whether to share anonymous usage statistics."
            } else {
                "An administrative action needs your attention."
            }
            .into();
            path = string(row, "admin.action");
            if path.is_empty() {
                path = "/admin".into();
            }
            if stats {
                action = "stats";
            } else if path == "/admin" || path.starts_with("/admin/") {
                native.clone_from(&path);
            }
        } else if truth(at(row, "referral")) {
            title = "Referral update".into();
            body = "View your referral activity and status.".into();
            path = "/referrals".into();
            action = "referrals";
        } else if truth(at(row, "identityChanges")) {
            title = "Account identities have changed".into();
            body = "Sandstorm updated how credentials link to your account.".into();
            action = "identity";
        } else if truth(at(row, "mailingListBonus")) {
            title = "Mailing list invitation".into();
            body = "View the invitation in the main shell.".into();
        }
        let href = self
            .main_url
            .join(&path)
            .ok()
            .filter(|u| {
                u.origin() == self.main_url.origin()
                    && (!grain_id.is_empty() || u.as_str().len() <= 1024)
            })
            .map(|u| u.to_string())
            .unwrap_or_else(|| self.main_url.origin().ascii_serialization());
        Ok(Entry {
            key: string(row, "_id"),
            sender_picture_url: picture,
            sender_name: clipped(&sender, 160, ""),
            native_path: native,
            native_action: action.into(),
            title: clipped(&title, 160, ""),
            body: clipped(&body, 512, ""),
            href,
            unread: truth(at(row, "isUnread")),
            ongoing: truth(at(row, "ongoing")),
            timestamp: date(at(row, "timestamp")),
        })
    }
}

fn grain_notification_path(origin: &reqwest::Url, grain: &str, path: &str) -> String {
    if !crate::backup::valid_id(grain) {
        return String::new();
    }
    let base = format!("/grain/{grain}");
    if path.is_empty() || path.chars().any(|c| c == '\\' || c.is_control()) {
        return base;
    }
    if let Ok(url) = origin.join(&format!("{base}/{}", path.trim_start_matches('/'))) {
        if url.path() == base
            || url
                .path()
                .strip_prefix(&base)
                .is_some_and(|p| p.starts_with('/'))
        {
            let mut target = url.path().to_owned();
            if let Some(query) = url.query() {
                target.push('?');
                target.push_str(query);
            }
            if let Some(fragment) = url.fragment() {
                target.push('#');
                target.push_str(fragment);
            }
            return target;
        }
    }
    base
}

#[cfg(test)]
mod watch_tests;

#[cfg(test)]
mod tests {
    use super::grain_notification_path;

    #[test]
    fn notification_paths_stay_in_the_grain() {
        let origin = reqwest::Url::parse("https://shell.invalid").unwrap();
        for path in ["../other", "%2e%2e/admin", "x\ny", "a\\b"] {
            assert_eq!(grain_notification_path(&origin, "g", path), "/grain/g");
        }
        assert_eq!(
            grain_notification_path(&origin, "g", "folder/../doc?q=1#p"),
            "/grain/g/doc?q=1#p"
        );
        assert_eq!(grain_notification_path(&origin, "../bad", ""), "");
    }
}
