//! Grain-originated activity has no acting account. Its subscribers, mentions and
//! permission checks are evaluated together with publication in a Mongo transaction.
use super::{
    presentation::{string, truth},
    shared_links::Principal,
    storage_error, writes, Error, Repository,
};
use crate::sandstorm_capnp::activity_capnp::activity_event;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    ClientSession,
};
use std::collections::{BTreeMap, HashSet};

pub(crate) struct BackgroundActivity {
    kind: i32,
    path: String,
    thread: Option<String>,
    caption: Document,
    users: Vec<ActivityUser>,
}

struct ActivityUser {
    proof: Document,
    notify: bool,
    can_view: bool,
}

impl BackgroundActivity {
    pub(crate) fn read(event: activity_event::Reader<'_>) -> capnp::Result<Self> {
        let display = event.get_notification()?;
        let capnp::dynamic_value::Reader::Struct(caption) = display.get_caption()?.into() else {
            unreachable!()
        };
        let mut caption = super::package_manifest::structure(caption)?;
        if !caption.contains_key("defaultText") {
            caption.insert("defaultText", "");
        }
        Ok(Self {
            kind: event.get_type().into(),
            path: event.get_path()?.to_str()?.into(),
            thread: if event.has_thread() {
                Some(event.get_thread()?.get_path()?.to_str()?.into())
            } else {
                None
            },
            caption,
            users: Vec::new(),
        })
    }

    pub(crate) fn add_user(&mut self, proof: Document, notify: bool, can_view: bool) {
        self.users.push(ActivityUser {
            proof,
            notify,
            can_view,
        })
    }
}

#[derive(Default)]
struct Recipient {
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

impl Repository {
    pub(crate) async fn record_background_activity(
        &self,
        grain: &str,
        event: &BackgroundActivity,
    ) -> Result<(), Error> {
        writes::retry_aborted(|| self.publish_background_activity(grain, event)).await
    }

    pub(crate) async fn activity_type_is_current(
        &self,
        grain: &str,
        kind: u16,
    ) -> Result<bool, Error> {
        Ok(self
            .activity_type(grain, kind.into(), None)
            .await?
            .is_some())
    }

    async fn activity_type(
        &self,
        grain: &str,
        kind: i32,
        tx: Option<&mut ClientSession>,
    ) -> Result<Option<(String, Document)>, Error> {
        let grains = self.db.collection::<Document>("grains");
        let query = grains
            .find_one(doc! {"_id":grain,"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(doc! {"userId":1,"cachedViewInfo.eventTypes":{"$slice":[kind,1]}});
        let row = match tx {
            Some(tx) => query.session(tx).await,
            None => query.await,
        }
        .map_err(storage_error("activity.grain"))?
        .ok_or(Error::GrainUnavailable)?;
        let kind = row
            .get_document("cachedViewInfo")
            .ok()
            .and_then(|info| info.get_array("eventTypes").ok())
            .and_then(|types| types.first())
            .and_then(Bson::as_document)
            .ok_or(Error::Invalid("Unknown grain activity type."))?;
        if truth(kind.get("obsolete")) {
            return Ok(None);
        }
        let owner = row.get_str("userId").map_err(|_| Error::GrainUnavailable)?;
        Ok(Some((owner.into(), kind.clone())))
    }

    async fn publish_background_activity(
        &self,
        grain: &str,
        event: &BackgroundActivity,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("activity.session"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("activity.begin"))?;
        let grains = self.db.collection::<Document>("grains");
        let Some((owner, kind)) = self.activity_type(grain, event.kind, Some(&mut tx)).await?
        else {
            return Ok(());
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
            r.notify |= user.notify;
        }
        if notify_subscribers {
            recipients.entry(owner.into()).or_default().notify = true;
        }
        // A matching mute also applies to an explicit mention.
        if recipients.values().any(|r| r.notify) {
            self.activity_subscriptions(
                &mut tx,
                grain,
                event.thread.as_deref(),
                notify_subscribers,
                &mut recipients,
            )
            .await?;
        }
        let tokens = self.db.collection::<Document>("apiTokens");
        let seen = doc! {"grainId":grain, "owner.user.seenAllActivity":true};
        if mark_unread && !matches!(visibility, Visibility::Everyone) {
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
        let now = DateTime::now();
        for (account, r) in recipients {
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
            match self
                .check_permissions_held(&mut tx, grain, Principal::Account(account.clone()), bits)
                .await
            {
                Ok(true) => {}
                Ok(false) | Err(Error::SharedLinkUnavailable) => continue,
                Err(e) => return Err(e),
            }
            if r.notify && !r.muted {
                self.deliver_activity(&mut tx, grain, event, &kind, &account, now)
                    .await?;
            }
            if mark_unread && !matches!(visibility, Visibility::Everyone) {
                readers.push(account);
            }
        }
        if mark_unread {
            let all = matches!(visibility, Visibility::Everyone);
            if all || readers.iter().any(|a| a == owner) {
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
        grain: &str,
        event: &BackgroundActivity,
        kind: &Document,
        account: &str,
        now: DateTime,
    ) -> Result<(), Error> {
        let text = kind
            .get_document("verbPhrase")
            .cloned()
            .unwrap_or_else(|_| doc! {"defaultText":""});
        let mut group = doc! {"userId":account,"grainId":grain,"path":&event.path,"eventType":event.kind,
        "initiatingAccount":{"$exists":false},"initiatorAnonymous":{"$exists":false}};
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
                    "$inc":{"count":1},"$set":{"nativeBackgroundGroup":true,"isUnread":true,"timestamp":now,"text":&text},
                    "$setOnInsert":{"_id":ObjectId::new().to_hex()}
                },
            )
            .sort(doc! {"nativeBackgroundGroup":-1,"_id":1})
            .upsert(true)
            .return_document(mongodb::options::ReturnDocument::After)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(super::error::activity_upsert_error)?
            .ok_or(Error::Unavailable)?;
        self.db.collection::<Document>("desktopNotifications").insert_one(doc!{
            "_id":ObjectId::new().to_hex(),"userId":account,"notificationId":string(&row,"_id"),"creationDate":now,
            "appActivity":{"grainId":grain,"path":&event.path,"body":&event.caption,"actionText":text}
        }).session(tx).await.map_err(storage_error("activity.desktop"))?;
        Ok(())
    }
}
