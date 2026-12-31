//! Grain and session activity share delivery. Subscribers, mentions and
//! permission checks are evaluated together with publication in a Mongo transaction.
use super::{
    presentation::{string, truth},
    shared_links::{Principal, ProofRows},
    storage_error, writes, Error, Repository,
};
use crate::sandstorm_capnp::activity_capnp::activity_event;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    ClientSession,
};
use std::collections::{BTreeMap, HashSet};

pub struct GrainActivity {
    kind: i32,
    generation: u32,
    path: String,
    thread: Option<String>,
    details: Document,
    users: Vec<ActivityUser>,
}

#[derive(Clone, Copy)]
pub struct ActivitySession<'a> {
    pub id: &'a str,
    pub launch: &'a super::AppLaunch,
    pub info: &'a Document,
    pub mask: &'a [bool],
}

struct ActivityUser {
    proof: Document,
    notify: bool,
    can_view: bool,
}

impl GrainActivity {
    pub fn read(event: activity_event::Reader<'_>, generation: u32) -> capnp::Result<Self> {
        let display = event.get_notification()?;
        let details = doc! {
            "thread":super::activity_text::read(event.get_thread()?.get_title()?,120,false)?,
            "caption":super::activity_text::read(display.get_caption()?,160,false)?,
            "body":super::activity_text::read(display.get_body()?,1024,true)?
        };
        Ok(Self {
            details,
            kind: event.get_type().into(),
            generation,
            path: event.get_path()?.to_str()?.into(),
            thread: if event.has_thread() {
                Some(event.get_thread()?.get_path()?.to_str()?.into())
            } else {
                None
            },
            users: Vec::new(),
        })
    }

    pub fn add_user(&mut self, proof: Document, notify: bool, can_view: bool) {
        self.users.push(ActivityUser {
            proof,
            notify,
            can_view,
        })
    }
}

#[derive(Default)]
struct Recipient {
    direct: bool,
    listed: bool,
    can_view: bool,
    notify: bool,
    muted: bool,
}

enum Visibility {
    Everyone,
    Permission(usize),
    Explicit,
}

impl Visibility {
    fn read(kind: &Document) -> Result<Self, Error> {
        let requirement = match kind.get("requiredPermission") {
            None => return Ok(Self::Everyone),
            Some(Bson::Document(d)) if d.len() == 1 => d,
            _ => return Err(Error::GrainUnavailable),
        };
        if requirement.contains_key("everyone") {
            Ok(Self::Everyone)
        } else if requirement.contains_key("explicitList") {
            Ok(Self::Explicit)
        } else {
            super::app_updates::number(requirement.get("permissionIndex"))
                .and_then(|i| usize::try_from(i).ok())
                .map(Self::Permission)
                .ok_or(Error::GrainUnavailable)
        }
    }
}

enum ActivityType {
    Uncached,
    Obsolete,
    Current(String, Document, Option<Document>),
}

impl Repository {
    pub async fn record_activity(
        &self,
        grain: &str,
        event: &GrainActivity,
        session: Option<ActivitySession<'_>>,
    ) -> Result<(), Error> {
        writes::retry_aborted(|| self.publish_activity(grain, event, session)).await
    }

    pub async fn activity_type_is_current(
        &self,
        grain: &str,
        kind: u16,
        generation: u32,
    ) -> Result<Option<bool>, Error> {
        Ok(
            match self
                .activity_type(grain, kind.into(), generation, None)
                .await?
            {
                ActivityType::Uncached => None,
                ActivityType::Obsolete => Some(false),
                ActivityType::Current(..) => Some(true),
            },
        )
    }

    pub async fn cache_background_schema(
        &self,
        grain: &str,
        generation: u32,
        mut info: Document,
    ) -> Result<(), Error> {
        let mut filter = doc! {"_id":grain,"trashed":{"$exists":false},"suspended":{"$ne":true},"rustPendingUpgrade":{"$exists":false}};
        if generation == 0 {
            filter.insert(
                "$or",
                [
                    doc! {"rustUpgradeGeneration":{"$exists":false}},
                    doc! {"rustUpgradeGeneration":0},
                ]
                .to_vec(),
            );
            filter.insert("cachedViewInfo.eventTypes", doc! {"$exists":false});
        } else {
            filter.insert("rustUpgradeGeneration", i64::from(generation));
        }
        filter.insert(
            "cachedViewInfo.rustActivitySchemaGeneration",
            doc! {"$ne":i64::from(generation)},
        );
        filter.insert(
            "cachedViewInfo.rustBackgroundActivity.generation",
            doc! {"$ne":i64::from(generation)},
        );
        let mut schema = doc! {"generation":i64::from(generation)};
        for key in ["eventTypes", "roles", "permissions"] {
            if let Some(value) = info.remove(key) {
                schema.insert(key, value);
            }
        }
        // A concurrent schema refresh wins. The caller rechecks the chosen
        // type before staging and again when committing the activity.
        self.db
            .collection::<Document>("grains")
            .update_one(
                filter,
                doc! {"$set":{"cachedViewInfo.rustBackgroundActivity":schema}},
            )
            .await
            .map_err(storage_error("activity.refresh_schema"))?;
        Ok(())
    }

    async fn activity_type(
        &self,
        grain: &str,
        kind: i32,
        generation: u32,
        tx: Option<&mut ClientSession>,
    ) -> Result<ActivityType, Error> {
        let grains = self.db.collection::<Document>("grains");
        let mut projection = doc! {"userId":1,"rustUpgradeGeneration":1,
        "cachedViewInfo.rustActivitySchemaGeneration":1,"cachedViewInfo.eventTypes":{"$slice":[kind,1]},
        "cachedViewInfo.rustBackgroundActivity.generation":1,
        "cachedViewInfo.rustBackgroundActivity.eventTypes":{"$slice":[kind,1]}};
        if tx.is_some() {
            projection.extend(
                doc! {"private":1,"cachedViewInfo.rustBackgroundActivity.roles":1,
                "cachedViewInfo.rustBackgroundActivity.permissions":1},
            );
        }
        let query = grains
            .find_one(doc! {"_id":grain,"trashed":{"$exists":false},"suspended":{"$ne":true},"rustPendingUpgrade":{"$exists":false}})
            .projection(projection);
        let row = match tx {
            Some(tx) => query.session(tx).await,
            None => query.await,
        }
        .map_err(storage_error("activity.grain"))?
        .ok_or(Error::GrainUnavailable)?;
        if super::installation_upgrade::upgrade_generation(&row)? != generation {
            return Err(Error::GrainUnavailable);
        }
        // A background service may start before getViewInfo refreshes the
        // schema after an upgrade. Unstamped legacy schemas belong to generation zero.
        let Ok(view) = row.get_document("cachedViewInfo") else {
            return Ok(ActivityType::Uncached);
        };
        let stamp = view.get("rustActivitySchemaGeneration");
        let legacy_schema = generation == 0 && stamp.is_none() && view.contains_key("eventTypes");
        let (schema, background) =
            if legacy_schema || stamp.and_then(Bson::as_i64) == Some(i64::from(generation)) {
                (view, false)
            } else if let Some(cold) = view
                .get_document("rustBackgroundActivity")
                .ok()
                .filter(|cold| cold.get_i64("generation").ok() == Some(i64::from(generation)))
            {
                (cold, true)
            } else {
                return Ok(ActivityType::Uncached);
            };
        let kind = schema
            .get_array("eventTypes")
            .ok()
            .and_then(|types| types.first())
            .and_then(Bson::as_document)
            .ok_or(Error::Invalid("Unknown grain activity type."))?;
        if truth(kind.get("obsolete")) {
            return Ok(ActivityType::Obsolete);
        }
        let owner = row.get_str("userId").map_err(|_| Error::GrainUnavailable)?;
        // The cold schema is authoritative only for this supervisor's event.
        // Seed its root permission proof without changing shared grant metadata.
        let authority = background.then(|| {
            let mut grain = doc! {"userId":owner};
            if let Some(private) = row.get("private") {
                grain.insert("private", private.clone());
            }
            let mut roles = Document::new();
            for field in ["permissions", "roles"] {
                if let Some(value) = schema.get(field) {
                    roles.insert(field, value.clone());
                }
            }
            grain.insert("cachedViewInfo", roles);
            grain
        });
        Ok(ActivityType::Current(owner.into(), kind.clone(), authority))
    }

    async fn publish_activity(
        &self,
        grain: &str,
        event: &GrainActivity,
        session: Option<ActivitySession<'_>>,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("activity.session"))?;
        tx.start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .await
            .map_err(storage_error("activity.begin"))?;
        let account = if let Some(session) = session {
            let (mask, _, account) = self
                .gateway_permissions_in(
                    &mut tx,
                    session.id,
                    session.launch,
                    session.info,
                    session.mask.len(),
                )
                .await?;
            if mask != session.mask || session.launch.start.grain != grain {
                return Err(Error::GrainUnavailable);
            }
            account
        } else {
            None
        };
        let actor = account.as_ref().and_then(|a| a.get_str("_id").ok());
        let grains = self.db.collection::<Document>("grains");
        let (owner, kind, authority) = match self
            .activity_type(grain, event.kind, event.generation, Some(&mut tx))
            .await?
        {
            ActivityType::Uncached => return Err(Error::GrainUnavailable),
            ActivityType::Obsolete => return Ok(()),
            ActivityType::Current(owner, kind, authority) => (owner, kind, authority),
        };
        let owner = owner.as_str();
        let visibility = Visibility::read(&kind)?;
        let notify_subscribers = truth(kind.get("notifySubscribers"));
        let mark_unread = !truth(kind.get("suppressUnread"));
        let mut recipients = BTreeMap::<String, Recipient>::new();
        for user in &event.users {
            let account = self.identity_proof_account(&mut tx, &user.proof).await?;
            let r = recipients.entry(account).or_default();
            r.listed = true;
            r.can_view |= user.can_view;
            r.direct |= user.notify;
            r.notify |= user.notify;
        }
        let listed_only = matches!(visibility, Visibility::Explicit);
        if notify_subscribers && (!listed_only || recipients.contains_key(owner)) {
            recipients.entry(owner.into()).or_default().notify = true;
        }
        // A matching mute also applies to an explicit mention.
        if (notify_subscribers && !recipients.is_empty()) || recipients.values().any(|r| r.notify) {
            self.activity_subscriptions(
                &mut tx,
                grain,
                event.thread.as_deref(),
                notify_subscribers,
                listed_only,
                &mut recipients,
            )
            .await?;
        }
        if let Some(account) = actor {
            // Grain-wide and thread subscriptions are distinct. An existing mute wins.
            let grain_wide = truth(kind.get("autoSubscribeToGrain"));
            let thread = event
                .thread
                .as_deref()
                .filter(|path| !path.is_empty() && truth(kind.get("autoSubscribeToThread")));
            let subscriptions = self.db.collection::<Document>("activitySubscriptions");
            for path in [grain_wide.then_some(""), thread].into_iter().flatten() {
                let mut filter = doc! {"grainId":grain, "accountId":account};
                // Concurrent first subscriptions choose the same ID. A duplicate retries the transaction.
                let key = serde_json::to_string(&(grain, account, path))
                    .map_err(|_| Error::Unavailable)?;
                filter.insert(
                    "threadPath",
                    if path.is_empty() {
                        Bson::Document(doc! {"$exists":false})
                    } else {
                        path.into()
                    },
                );
                subscriptions
                    .update_one(
                        filter,
                        doc! {"$setOnInsert":{"_id":super::token_hash(&key)}},
                    )
                    .upsert(true)
                    .session(&mut tx)
                    .await
                    .map_err(super::error::upsert_error("activity.bell"))?;
            }
        }
        let tokens = self.db.collection::<Document>("apiTokens");
        let mut seen = doc! {"grainId":grain, "owner.user.seenAllActivity":true};
        if let Some(account) = actor {
            seen.insert("owner.user.accountId", doc! {"$ne":account});
        }
        if mark_unread && matches!(visibility, Visibility::Permission(_)) {
            recipients.entry(owner.into()).or_default();
            for id in tokens
                .distinct("owner.user.accountId", seen.clone())
                .session(&mut tx)
                .await
                .map_err(storage_error("activity.readers"))?
            {
                if let Some(id) = id.as_str() {
                    recipients.entry(id.into()).or_default();
                }
            }
        }
        let mut readers = Vec::new();
        let (text, details) =
            super::activity_text::bounded(kind.get_document("verbPhrase").ok(), &event.details);
        let delivery = ActivityDelivery {
            event,
            text,
            details,
            grain,
            now: DateTime::now(),
            user: match (session, account.as_ref()) {
                (_, Some(account)) => Some(doc! {"accountId":actor,
                "name":string(account,"profile.name"),"avatarUrl":self.canonical_picture(account,256)}),
                (Some(_), None) => Some(doc! {"anonymous":true}),
                _ => None,
            },
        };
        let mut proof_rows = ProofRows::default();
        if let Some(authority) = authority {
            proof_rows.set_grain(grain, authority);
        }
        for (account, r) in recipients {
            if Some(account.as_str()) == actor {
                continue;
            }
            if !r.notify && (!mark_unread || matches!(visibility, Visibility::Everyone)) {
                continue;
            }
            let mut bits = HashSet::new();
            match visibility {
                Visibility::Explicit if !r.listed => continue,
                Visibility::Permission(bit) if !r.can_view => {
                    bits.insert(bit);
                }
                _ => {}
            }
            let permission = bits.iter().next().map(|i| *i as i64);
            match proof_rows
                .permits(
                    self,
                    &mut tx,
                    grain,
                    Principal::Account(account.clone()),
                    bits,
                )
                .await
            {
                Ok(true) => {}
                Ok(false) | Err(Error::SharedLinkUnavailable) => continue,
                Err(e) => return Err(e),
            }
            if r.notify && !r.muted {
                self.deliver_activity(&mut tx, &delivery, &account, permission, r.direct)
                    .await?;
            }
            if mark_unread && !matches!(visibility, Visibility::Everyone) {
                readers.push(account);
            }
        }
        if mark_unread {
            let all = matches!(visibility, Visibility::Everyone);
            if Some(owner) != actor && (all || readers.iter().any(|a| a == owner)) {
                grains
                    .update_one(
                        doc! {"_id":grain,"ownerSeenAllActivity":true},
                        doc! {"$unset":{"ownerSeenAllActivity":1}},
                    )
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("activity.owner_unread"))?;
            }
            let mut query = seen;
            if !all {
                query.insert("owner.user.accountId", doc! {"$in":readers});
            }
            tokens
                .update_many(query, doc! {"$unset":{"owner.user.seenAllActivity":1}})
                .session(&mut tx)
                .await
                .map_err(storage_error("activity.unread"))?;
        }
        writes::commit_once_more_if_unknown(&mut tx).await
    }

    async fn activity_subscriptions(
        &self,
        tx: &mut ClientSession,
        grain: &str,
        thread: Option<&str>,
        notify_subscribers: bool,
        listed_only: bool,
        recipients: &mut BTreeMap<String, Recipient>,
    ) -> Result<(), Error> {
        let mut query = doc! {"grainId":grain};
        if let Some(path) = thread.filter(|path| !path.is_empty()) {
            query.insert(
                "$or",
                vec![
                    doc! {"threadPath":{"$exists":false}},
                    doc! {"threadPath":path},
                ],
            );
        } else {
            query.insert("threadPath", doc! {"$exists":false});
        }
        if !notify_subscribers {
            query.insert("mute", true);
        }
        if !notify_subscribers || listed_only {
            query.insert(
                "accountId",
                doc! {"$in":recipients.keys().collect::<Vec<_>>()},
            );
        }
        let mut subs = self
            .db
            .collection::<Document>("activitySubscriptions")
            .find(query)
            .projection(doc! {"accountId":1,"mute":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("activity.subscriptions"))?;
        while let Some(row) = subs
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("activity.subscriptions"))?
        {
            let r = recipients
                .entry(
                    row.get_str("accountId")
                        .map_err(|_| Error::GrainUnavailable)?
                        .into(),
                )
                .or_default();
            r.muted |= truth(row.get("mute"));
            r.notify |= notify_subscribers;
        }
        Ok(())
    }

    async fn deliver_activity(
        &self,
        tx: &mut ClientSession,
        delivery: &ActivityDelivery<'_>,
        account: &str,
        permission: Option<i64>,
        direct: bool,
    ) -> Result<(), Error> {
        let ActivityDelivery {
            grain,
            event,
            text,
            details,
            now,
            user,
        } = delivery;
        let mut group = doc! {"userId":account,"grainId":*grain,"path":&event.path,"eventType":event.kind,
        "initiatingAccount":{"$exists":false},"initiatorAnonymous":{"$exists":false}};
        let marker = if let Some(user) = user {
            if let Ok(id) = user.get_str("accountId") {
                group.insert("initiatingAccount", id);
            } else {
                group.insert("initiatorAnonymous", true);
            }
            "nativeSessionGroup"
        } else {
            "nativeBackgroundGroup"
        };
        group.insert(
            "threadPath",
            event.thread.as_ref().map_or_else(
                || Bson::Document(doc! {"$exists":false}),
                |s| s.clone().into(),
            ),
        );
        let row = self
            .db
            .collection::<Document>("notifications")
            .find_one_and_update(
                group,
                doc! {
                    "$inc":{"count":1},"$set":{marker:true,"isUnread":true,"timestamp":now,"text":text,"details":details,"permissionIndex":permission,"direct":direct},
                    "$setOnInsert":{"_id":ObjectId::new().to_hex()}
                },
            )
            .sort(doc! {marker:-1,"_id":1})
            .upsert(true)
            .return_document(mongodb::options::ReturnDocument::After)
            .projection(doc! {"_id":1,"count":1})
            .session(&mut *tx)
            .await
            .map_err(super::error::upsert_error("activity.bell"))?
            .ok_or(Error::Unavailable)?;
        let excluded = self.enqueue_push(tx, account, grain, &row, *now).await?;
        let mut activity = doc! {"grainId":*grain,"path":&event.path,"body":details.get("caption"),"actionText":text};
        if let Some(user) = user {
            activity.insert("user", user);
        }
        self.db.collection::<Document>("desktopNotifications").insert_one(doc!{
            "_id":ObjectId::new().to_hex(),"userId":account,"notificationId":string(&row,"_id"),"creationDate":now,
            "appActivity":activity,"excludedSessions":excluded
        }).session(tx).await.map_err(storage_error("activity.desktop"))?;
        Ok(())
    }
}

struct ActivityDelivery<'a> {
    event: &'a GrainActivity,
    text: Document,
    details: Document,
    grain: &'a str,
    now: DateTime,
    user: Option<Document>,
}

#[cfg(test)]
mod fanout_tests;
#[cfg(test)]
mod generation_tests;
