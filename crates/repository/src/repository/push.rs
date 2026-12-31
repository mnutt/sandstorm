//! Server-only push registrations. A session can share one browser endpoint
//! among several installed grains. Preference edits preserve the binding.
use super::{
    activity_text, hash,
    presentation::{at, millis, string, truth},
    sessions::session_key,
    shared_links::{Principal, ProofRows},
    storage_error, Error, Repository,
};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    options::{IndexOptions, ReturnDocument},
    ClientSession, IndexModel,
};
use serde_json::{json, Value};
use std::collections::HashSet;

const DEVICES: &str = "rustPushDevices";
pub(super) const DESKTOP_BATCH: usize = 64;
const JOBS: &str = "rustPushJobs";
const DISABLED: &str = "disableWebPush";
fn id() -> String {
    ObjectId::new().to_hex()
}
fn now() -> i64 {
    DateTime::now().timestamp_millis()
}
fn store(e: mongodb::error::Error) -> Error {
    storage_error("push")(e)
}
fn pins(d: &Document) -> impl Iterator<Item = &Document> {
    d.get_array("pins")
        .into_iter()
        .flatten()
        .filter_map(Bson::as_document)
}
fn enabled(d: &Document) -> bool {
    truth(d.get("enabled"))
}
fn pin<'a>(d: &'a Document, g: &str) -> Option<&'a Document> {
    pins(d).find(|p| p.get_str("grain").ok() == Some(g))
}
fn route<'a>(d: &'a Document, g: &str) -> Option<&'a Document> {
    if let Some(p) = pin(d, g).filter(|p| enabled(p)) {
        return Some(p);
    }
    let scope = string(d, "scope");
    (enabled(d) && (scope == "all" || scope == "remaining" || scope == format!("grain:{g}")))
        .then_some(d)
}
fn preference(d: &Document, g: &str) -> Value {
    let p = if g.is_empty() { Some(d) } else { pin(d, g) };
    json!({"registered":d.contains_key("binding"),"revision":d.get_str("revision").ok(),
        "enabled":p.is_some_and(enabled),"scope":d.get_str("scope").unwrap_or("remaining"),
        "preview":p.and_then(|v|v.get_str("preview").ok()).unwrap_or("full"),
        "hasPins":pins(d).any(enabled)})
}
pub struct PushUser {
    pub account: String,
    pub session: String,
}
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct Subscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

#[derive(serde::Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Preview {
    Full,
    Summary,
    Private,
}
impl Preview {
    fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Summary => "summary",
            Self::Private => "private",
        }
    }
}
pub enum Change<'a> {
    Register(&'a Subscription),
    Renew(&'a Subscription),
    Preferences {
        grain: &'a str,
        enabled: bool,
        preview: Preview,
        scope: &'a str,
    },
    Disable,
}
pub enum Completion {
    Retry(i64),
    ReleaseFallback,
    Done,
}

pub struct Delivery {
    pub device: Document,
    pub title: String,
    pub body: String,
    pub grain: String,
    pub badge: Option<u64>,
    pub private: bool,
}
impl Repository {
    pub(super) async fn ensure_push_indexes(&self) -> Result<(), Error> {
        for (name, keys, unique) in [
            (DEVICES, doc! {"endpointHash":1}, true),
            (DEVICES, doc! {"userId":1}, false),
            (JOBS, doc! {"due":1}, false),
            (JOBS, doc! {"userId":1,"notification":1}, false),
            (
                "notifications",
                doc! {"userId":1,"isUnread":1,"grainId":1},
                false,
            ),
            (
                "desktopNotifications",
                doc! {"userId":1,"creationDate":1},
                false,
            ),
        ] {
            self.db
                .collection::<Document>(name)
                .create_index(
                    IndexModel::builder()
                        .keys(keys)
                        .options(
                            IndexOptions::builder()
                                .unique(unique.then_some(true))
                                .build(),
                        )
                        .build(),
                )
                .await
                .map_err(store)?;
        }
        Ok(())
    }
    pub async fn push_user(&self, token: &str, key: &str) -> Result<PushUser, Error> {
        let a = self.authorize(token).await?;
        if hash(&a.account_id) != key {
            return Err(Error::Unauthorized);
        }
        Ok(PushUser {
            account: a.account_id,
            session: session_key(token)?,
        })
    }
    pub async fn push_disabled(&self) -> Result<bool, Error> {
        Ok(self
            .find("settings", doc! {"_id":DISABLED})
            .await?
            .is_some_and(|r| truth(r.get("value"))))
    }
    pub async fn push_key(
        &self,
        generate: impl FnOnce() -> Result<String, Error>,
    ) -> Result<String, Error> {
        if let Some(row) = self.find("rustPushKeys", doc! {"_id":"vapid"}).await? {
            return Ok(string(&row, "key"));
        }
        let candidate = generate()?;
        let row = self
            .db
            .collection::<Document>("rustPushKeys")
            .find_one_and_update(
                doc! {"_id":"vapid"},
                doc! {"$setOnInsert":{"key":candidate}},
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await
            .map_err(store)?
            .ok_or(Error::Unavailable)?;
        Ok(string(&row, "key"))
    }
    pub async fn push_status(
        &self,
        u: &PushUser,
        grain: &str,
        subscription: &Subscription,
        lang: &str,
    ) -> Result<Value, Error> {
        let d = self
            .find(DEVICES, doc! {"_id":&u.session,"userId":&u.account})
            .await?
            .unwrap_or_default();
        if !d.is_empty() && string(&d, "lang") != lang {
            self.db
                .collection::<Document>(DEVICES)
                .update_one(
                    doc! {"_id":&u.session,"revision":string(&d,"revision")},
                    doc! {"$set":{"lang":lang}},
                )
                .await
                .map_err(store)?;
        }
        let mut v = preference(&d, grain);
        v["matches"] = json!(
            !d.is_empty()
                && string(&d, "endpoint") == subscription.endpoint
                && string(&d, "p256dh") == subscription.p256dh
                && string(&d, "auth") == subscription.auth
        );
        Ok(v)
    }
    async fn push_allowed(&self, session: &str, account: &str) -> Result<bool, Error> {
        let a = self.authorize_key(session).await?;
        if a.account_id != account {
            return Ok(false);
        }
        let mut tx = self.notification_snapshot().await?;
        self.account_is_invited(&mut tx, &a).await
    }

    pub async fn push_change(
        &self,
        u: &PushUser,
        revision: Option<&str>,
        change: Change<'_>,
        lang: &str,
    ) -> Result<(), Error> {
        let register = matches!(change, Change::Register(_));
        if register != revision.is_none() {
            return Err(Error::GrantChanged);
        }
        let mut write = self.begin_write_with_key(&u.session).await?;
        let (tx, account) = write.parts();
        if account.account_id != u.account
            || (!matches!(change, Change::Disable) && !self.account_is_invited(tx, account).await?)
        {
            return Err(Error::Forbidden);
        }
        let devices = self.db.collection::<Document>(DEVICES);
        let selector = doc! {"_id":&u.session,"userId":&u.account,"revision":revision};
        let mut fields = doc! {"revision":id(),"lang":lang};
        match change {
            Change::Disable => {
                let result = devices
                    .delete_one(selector)
                    .session(tx)
                    .await
                    .map_err(store)?;
                return write
                    .finish(if result.deleted_count == 1 {
                        Ok(())
                    } else {
                        Err(Error::GrantChanged)
                    })
                    .await;
            }
            Change::Register(sub) | Change::Renew(sub) => {
                let endpoint = hash(&sub.endpoint);
                // Only an explicit opt-in may transfer an endpoint. A stale renewal
                // must never modify another session, even with matching keys.
                if register {
                    devices
                        .delete_one(doc! {
                            "endpointHash":&endpoint,"_id":{"$ne":&u.session},
                            "auth":&sub.auth,"p256dh":&sub.p256dh
                        })
                        .session(&mut *tx)
                        .await
                        .map_err(store)?;
                    if devices
                        .count_documents(doc! {"userId":&u.account})
                        .limit(16)
                        .session(&mut *tx)
                        .await
                        .map_err(store)?
                        >= 16
                    {
                        return Err(Error::Invalid("Device limit reached"));
                    }
                    fields.extend(
                        doc! {"enabled":false,"scope":"remaining","preview":"full","pins":[]},
                    );
                }
                fields.extend(doc! {"endpoint":&sub.endpoint,"p256dh":&sub.p256dh,"auth":&sub.auth,
                "endpointHash":endpoint,"binding":id(),"expires":DateTime::from_millis(account.expires)});
            }
            Change::Preferences {
                grain,
                enabled: on,
                preview,
                scope,
            } => {
                let preview = preview.name();
                if !(matches!(scope, "remaining" | "all")
                    || scope.strip_prefix("grain:").is_some_and(super::valid_id))
                {
                    return Err(Error::Invalid("Invalid preferences"));
                }
                if grain.is_empty() {
                    fields.extend(doc! {"enabled":on,"preview":preview,"scope":scope});
                } else {
                    let d = devices
                        .find_one(selector.clone())
                        .session(&mut *tx)
                        .await
                        .map_err(store)?
                        .ok_or(Error::GrantChanged)?;
                    let mut list: Vec<_> = pins(&d)
                        .filter(|p| string(p, "grain") != grain)
                        .cloned()
                        .collect();
                    if list.len() >= 128 {
                        let i = list
                            .iter()
                            .position(|p| !enabled(p))
                            .ok_or(Error::Invalid("Pin limit reached"))?;
                        list.remove(i);
                    }
                    list.push(doc! {"grain":grain,"enabled":on,"preview":preview});
                    fields.insert("pins", list);
                }
            }
        }
        let result = devices
            .update_one(selector, doc! {"$set":fields})
            .upsert(register)
            .session(tx)
            .await
            .map_err(|e| {
                if super::error::duplicate_key(&e) {
                    Error::GrantChanged
                } else {
                    store(e)
                }
            })?;
        let changed = result.matched_count == 1 || result.upserted_id.is_some();
        write
            .finish(if changed {
                Ok(())
            } else {
                Err(Error::GrantChanged)
            })
            .await
    }

    pub async fn push_devices(&self, u: &PushUser, all: bool) -> Result<Vec<Document>, Error> {
        let mut q = doc! {"userId":&u.account};
        if !all {
            q.insert("_id", &u.session);
        }
        self.db
            .collection::<Document>(DEVICES)
            .find(q)
            .limit(16)
            .await
            .map_err(store)?
            .try_collect()
            .await
            .map_err(store)
    }
    pub async fn live_device(
        &self,
        session: &str,
        binding: &str,
    ) -> Result<Option<Document>, Error> {
        let Some(d) = self
            .find(DEVICES, doc! {"_id":session,"binding":binding})
            .await?
        else {
            return Ok(None);
        };
        match self.push_allowed(session, &string(&d, "userId")).await {
            Ok(true) => Ok(Some(d)),
            Err(e @ Error::Storage(_)) => Err(e),
            _ => {
                self.expire_push(session, binding).await?;
                Ok(None)
            }
        }
    }
    pub async fn expire_push(&self, session: &str, binding: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>(DEVICES)
            .delete_one(doc! {"_id":session,"binding":binding})
            .await
            .map_err(store)?;
        Ok(())
    }

    pub(super) async fn enqueue_push(
        &self,
        tx: &mut ClientSession,
        account: &str,
        grain: &str,
        row: &Document,
        when: DateTime,
    ) -> Result<Vec<String>, Error> {
        let mut cursor = self
            .db
            .collection::<Document>(DEVICES)
            .find(doc! {"userId":account,"expires":{"$gt":when}})
            .projection(doc! {"binding":1,"enabled":1,"scope":1,"pins":1})
            .limit(16)
            .session(&mut *tx)
            .await
            .map_err(store)?;
        let mut targets = Vec::new();
        let mut primary = Vec::new();
        while let Some(d) = cursor.next(tx).await.transpose().map_err(store)? {
            if let Some(p) = route(&d, grain) {
                let binding = string(&d, "binding");
                let pinned = p.contains_key("grain");
                if pinned {
                    primary.push(binding.clone());
                }
                targets.push((
                    string(&d, "_id"),
                    binding,
                    pinned,
                    string(p, "scope") == "remaining",
                ));
            }
        }
        if targets.is_empty() {
            return Ok(vec![]);
        }
        let disabled = self
            .db
            .collection::<Document>("settings")
            .find_one(doc! {"_id":DISABLED,"value":true})
            .session(&mut *tx)
            .await
            .map_err(store)?;
        if disabled.is_some() {
            return Ok(vec![]);
        }
        let jobs = self.db.collection::<Document>(JOBS);
        let notification = string(row, "_id");
        let pending = jobs
            .count_documents(
                doc! {"userId":account,"expires":{"$gt":when},"notification":{"$ne":&notification}},
            )
            .limit(256)
            .session(&mut *tx)
            .await
            .map_err(store)?;
        if pending + targets.len() as u64 > 256 {
            return Ok(vec![]);
        }
        let mut excluded = Vec::new();
        for (session, binding, pinned, remaining) in targets {
            let waiting = if remaining { primary.clone() } else { vec![] };
            // Supersede pending retries, but preserve an in-flight lease until
            // its owner finishes. The new generation gets a fresh attempt budget.
            let due = DateTime::from_millis(when.timestamp_millis() + 1500);
            let fields = doc! {
                "userId":account, "notification":&notification, "session":&session,
                "binding":&binding, "pinned":pinned, "waiting":waiting,
                "count":row.get("count").ok_or(Error::Unavailable)?.clone(),
                "expires":DateTime::from_millis(when.timestamp_millis()+900000)
            };
            jobs.update_one(
                doc! {"_id":format!("{notification}:{binding}")},
                vec![doc! {"$replaceWith":{"$mergeObjects":[
                    "$$ROOT", {"$literal":fields}, {
                        "due":{"$cond":[{"$or":["$lease",{"$eq":["$attempts",0]}]},"$due",due]},
                        "attempts":0
                    }
                ]}}],
            )
            .upsert(true)
            .session(&mut *tx)
            .await
            .map_err(store)?;
            excluded.push(hash(&session));
        }
        Ok(excluded)
    }
    pub async fn claim_push(&self) -> Result<Option<Document>, Error> {
        let filter = doc! {
            "due":{"$lte":DateTime::now()}, "expires":{"$gt":DateTime::now()},
            "waiting.0":{"$exists":false}
        };
        let claim = doc! {
            "$set":{"lease":id(),"due":DateTime::from_millis(now()+60000)},
            "$inc":{"attempts":1}
        };
        self.db
            .collection::<Document>(JOBS)
            .find_one_and_update(filter, claim)
            .sort(doc! {"due":1})
            .return_document(ReturnDocument::After)
            .await
            .map_err(store)
    }
    pub async fn finish_push(&self, j: &Document, outcome: Completion) -> Result<(), Error> {
        let jobs = self.db.collection::<Document>(JOBS);
        let count = j.get("count").ok_or(Error::Unavailable)?.clone();
        let mut claim = doc! {"_id":string(j,"_id"),"lease":string(j,"lease"),"count":&count};
        if let Completion::Retry(ms) = outcome {
            let result = jobs
                .update_one(
                    claim.clone(),
                    doc! {"$set":{"due":DateTime::from_millis(now()+ms)},"$unset":{"lease":1}},
                )
                .await
                .map_err(store)?;
            if result.matched_count == 0 {
                claim.remove("count");
                self.release_newer(claim).await?;
            }
            return Ok(());
        }
        // The lease must still belong to this worker before it can release
        // or discard the other registrations waiting for this pin.
        let mut tx = self.db.client().start_session().await.map_err(store)?;
        tx.start_transaction().await.map_err(store)?;
        if jobs
            .delete_one(claim.clone())
            .session(&mut tx)
            .await
            .map_err(store)?
            .deleted_count
            == 0
        {
            tx.abort_transaction().await.map_err(store)?;
            claim.remove("count");
            return self.release_newer(claim).await;
        }
        if truth(j.get("pinned")) {
            let binding = string(j, "binding");
            let waiting = doc! {
                "userId":string(j,"userId"), "notification":string(j,"notification"),
                "count":count, "waiting":&binding
            };
            if matches!(outcome, Completion::ReleaseFallback) {
                jobs.update_many(waiting, doc! {"$pull":{"waiting":&binding}})
                    .session(&mut tx)
                    .await
                    .map_err(store)?;
            } else {
                jobs.delete_many(waiting)
                    .session(&mut tx)
                    .await
                    .map_err(store)?;
            }
        }
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }
    async fn release_newer(&self, claim: Document) -> Result<(), Error> {
        self.db
            .collection::<Document>(JOBS)
            .update_one(
                claim,
                doc! {
                    "$set":{"due":DateTime::from_millis(now()+1500)}, "$unset":{"lease":1}
                },
            )
            .await
            .map_err(store)?;
        Ok(())
    }
    async fn can_preview(&self, row: &Document) -> Result<bool, Error> {
        let mut tx = self.notification_snapshot().await?;
        self.preview_allowed(row, &mut tx, &mut ProofRows::default())
            .await
    }
    pub(super) async fn preview_allowed(
        &self,
        row: &Document,
        tx: &mut ClientSession,
        proofs: &mut ProofRows,
    ) -> Result<bool, Error> {
        let grain = string(row, "grainId");
        let account = string(row, "userId");
        let bits = millis(row.get("permissionIndex"))
            .and_then(|n| usize::try_from(n).ok())
            .into_iter()
            .collect::<HashSet<_>>();
        match proofs
            .permits(self, tx, &grain, Principal::Account(account), bits)
            .await
        {
            Err(Error::SharedLinkUnavailable | Error::GrainUnavailable) => Ok(false),
            result => result,
        }
    }
    pub(super) async fn badge(&self, account: &str, g: &str) -> Result<u64, Error> {
        let mut q = doc! {"userId":account,"isUnread":true};
        if !g.is_empty() {
            q.insert("grainId", g);
        }
        self.db
            .collection::<Document>("notifications")
            .count_documents(q)
            .await
            .map_err(store)
    }
    pub async fn push_delivery(&self, j: &Document) -> Result<Option<Delivery>, Error> {
        let a = string(j, "userId");
        let filter = doc! {"userId":&a,"_id":string(j,"notification"),"count":j.get("count").cloned(),"isUnread":true};
        let Some(row) = self.find("notifications", filter).await? else {
            return Ok(None);
        };
        let g = string(&row, "grainId");
        let Some(grain) = self
            .find(
                "grains",
                doc! {"_id":&g,"trashed":{"$exists":false},"suspended":{"$ne":true}},
            )
            .await?
        else {
            return Ok(None);
        };
        let owner = string(&grain, "userId") == a;
        let mut subs = doc! {"accountId":&a,"grainId":&g,"threadPath":{"$in":[Bson::Null,string(&row,"threadPath")]}};
        if !owner
            && !truth(row.get("direct"))
            && self
                .find("activitySubscriptions", subs.clone())
                .await?
                .is_none()
        {
            return Ok(None);
        }
        subs.insert("mute", true);
        if self.find("activitySubscriptions", subs).await?.is_some()
            || !self.can_preview(&row).await?
        {
            return Ok(None);
        }
        let Some(device) = self
            .live_device(&string(j, "session"), &string(j, "binding"))
            .await?
        else {
            return Ok(None);
        };
        let Some(p) = route(&device, &g) else {
            return Ok(None);
        };
        let pin = string(p, "grain");
        if p.contains_key("grain") != truth(j.get("pinned")) {
            return Ok(None);
        }
        let shared =
            pins(&device).filter(|p| enabled(p)).count() + usize::from(enabled(&device)) > 1;
        let badge = if shared {
            None
        } else {
            self.badge(&a, &pin).await.ok()
        };
        let mode = string(p, "preview");
        let lang = string(&device, "lang");
        let mut sender = String::new();
        if truth(row.get("initiatorAnonymous")) {
            sender = "Anonymous user".into();
        } else if let Ok(id) = row.get_str("initiatingAccount") {
            if let Some(u) = self.find("users", doc! {"_id":id}).await? {
                sender = string(&u, "profile.name");
            }
        }
        let action = activity_text::localized(&row, "text", &lang);
        let title = activity_text::clean(&format!("{sender} {action}"), 100, false);
        let mut lines = vec![];
        if owner {
            lines.push(string(&grain, "title"));
        } else if let Some(token) = self.db.collection::<Document>("apiTokens")
            .find_one(doc!{"grainId":&g,"owner.user.accountId":&a,"revoked":{"$ne":true},"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .sort(doc!{"created":1,"_id":1}).projection(doc!{"owner.user":1}).await.map_err(store)? {
            if let Some(user)=at(&token,"owner.user").and_then(Bson::as_document) {
                lines.push(super::presentation::shared_title(user));
            }
        }
        if mode == "full" {
            let grain = lines.first().map_or("", String::as_str);
            let details = activity_text::lines(&row, &lang, &action, grain);
            lines.extend(details);
        }
        let body = activity_text::clean(&lines.join("\n"), 480, true);
        Ok(Some(Delivery {
            device,
            title,
            body,
            grain: pin,
            badge,
            private: mode == "private",
        }))
    }
    pub async fn push_link(&self, u: &PushUser, g: &str, id: &str) -> Result<String, Error> {
        let row = self
            .find("notifications", doc! {"userId":&u.account,"_id":id})
            .await?
            .ok_or(Error::NotFound)?;
        let grain = string(&row, "grainId");
        if (!g.is_empty() && g != grain) || grain.is_empty() || !self.can_preview(&row).await? {
            return Err(Error::Forbidden);
        }
        Ok(super::snapshot::grain_notification_path(
            &self.main_url,
            &grain,
            &string(&row, "path"),
        ))
    }
    // A desktop row and the inbox change commit together. Claim rows by
    // session rather than by clock so concurrent tabs and late commits are safe.
    pub(super) async fn desktop_alerts(
        &self,
        account: &str,
        session: &str,
        grain: &str,
    ) -> Result<Vec<String>, Error> {
        let key = hash(session);
        let mut filter = doc! {
            "userId":account, "excludedSessions":{"$ne":&key},
            "creationDate":{"$gt":DateTime::from_millis(now()-30000)}
        };
        if !grain.is_empty() {
            filter.insert("appActivity.grainId", grain);
        }
        let rows = self.db.collection::<Document>("desktopNotifications");
        let mut alerts = Vec::new();
        while alerts.len() < DESKTOP_BATCH {
            let Some(row) = rows
                .find_one_and_update(filter.clone(), doc! {"$addToSet":{"excludedSessions":&key}})
                .projection(doc! {"notificationId":1})
                .sort(doc! {"creationDate":1})
                .await
                .map_err(store)?
            else {
                break;
            };
            alerts.push(string(&row, "notificationId"));
        }
        Ok(alerts)
    }
    pub async fn prune_push(&self) -> Result<(), Error> {
        let cutoff = DateTime::from_millis(now() - 7 * 86400000);
        self.db
            .collection::<Document>("notifications")
            .update_many(
                doc! {"details":{"$exists":true},"timestamp":{"$lt":cutoff}},
                doc! {"$unset":{"details":1}},
            )
            .await
            .map_err(store)?;
        Ok(())
    }
}
#[cfg(test)]
mod tests;
