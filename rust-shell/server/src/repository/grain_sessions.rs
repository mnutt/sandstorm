//! Account-session leases and the authority used by the private gateway router.
use super::{
    grain_management::validate_id,
    hash,
    login::secret,
    presentation::{at, clipped, shared_title, string, truth},
    shared_links::Principal,
    storage_error, Error, Repository,
};
use mongodb::bson::{doc, DateTime, Document};
#[cfg(test)]
mod readiness_tests;
#[cfg(test)]
mod renewal_tests;
mod view_info;
use view_info::ViewGeneration;

#[derive(Clone, Copy)]
struct AccountView<'a> {
    grain_id: &'a str,
    parent_origin: &'a str,
    resume: Option<&'a Resume>,
}

#[derive(Clone, Copy)]
struct ProviderQuery<'a> {
    packed: &'a [String],
    clauses: &'a std::sync::Arc<Vec<crate::powerbox::descriptor::Clause>>,
}

fn active_grain(id: &str) -> Document {
    active_grain_by("_id", id)
}

fn active_grain_by(field: &str, value: &str) -> Document {
    doc! {field:value, "trashed":{"$exists":false}, "$expr":{"$or":[
        {"$eq":[{"$type":"$suspended"},"missing"]}, {"$eq":["$suspended",false]}
    ]}}
}

pub(super) const LEASE_MS: i64 = crate::shell_capnp::GRAIN_LEASE_SECONDS as i64 * 1000;

const RECOVERY_MS: i64 = crate::shell_capnp::GRAIN_RECOVERY_SECONDS as i64 * 1000;

// Only rustShellLeaseExpires grants access. Mongo's TTL retains a loaded
// document's binding so the shell can reauthorize it after a long disconnect.
fn recovery_deadline(now: i64) -> DateTime {
    DateTime::from_millis(now + RECOVERY_MS)
}

pub(super) fn renew_view(now: i64, expires: i64, anonymous: bool) -> Vec<Document> {
    // Guest heartbeats can arrive out of order. Identified leases must also
    // honor any reduction in the remaining login lifetime.
    let mut update = doc! {
        "timestamp":{"$max":["$timestamp",now]},
        "rustShellLeaseExpires":expires,
    };
    if anonymous {
        update.insert(
            "rustShellLeaseExpires",
            doc! {"$max":["$rustShellLeaseExpires",expires]},
        );
    }
    vec![
        doc! {"$set":update},
        doc! {"$set":{"rustNativeExpiresAt":{"$cond":[
            {"$and":["$rustResume","$rustEverLoaded"]},
            {"$max":["$rustNativeExpiresAt",recovery_deadline(now)]},
            {"$toDate":"$rustShellLeaseExpires"}
        ]}}},
    ]
}

// The key belongs to the browser document. Each connection owns one generation.
// A lost reply can be retried with a higher generation and the same credential.
pub(crate) struct Resume {
    pub lease: String,
    pub generation: u32,
    pub key: String,
}

impl Resume {
    pub fn read(input: crate::shell_capnp::resume::Reader<'_>) -> capnp::Result<Self> {
        let lease = input.get_lease()?.to_str()?;
        let key = input.get_key()?.to_str()?;
        let generation = input.get_generation();
        if lease.len() > 128
            || key.len() > 64
            || lease.is_empty() != key.is_empty()
            || lease.is_empty() != (generation == 0)
        {
            return Err(capnp::Error::failed(
                "Invalid grain recovery request".into(),
            ));
        }
        Ok(Self {
            lease: lease.into(),
            generation,
            key: if lease.is_empty() {
                secret().map_err(|_| capnp::Error::failed("Cannot create recovery key".into()))?
            } else {
                key.to_owned()
            },
        })
    }
}

impl Repository {
    // Both open paths have already authorized the new view in this transaction.
    // On resume, match its complete identity against the *existing* row and only
    // transfer ownership and deadlines. Never replace the app's live session.
    pub(super) async fn save_view(
        &self,
        tx: &mut mongodb::ClientSession,
        mut row: Document,
        resume: Option<&Resume>,
    ) -> Result<(), Error> {
        let sessions = self.db.collection::<Document>("sessions");
        if let Some(resume) = resume {
            row.insert("rustResumeGeneration", resume.generation);
            if !resume.lease.is_empty() {
                let now = DateTime::now();
                row.insert(
                    "rustNativeExpiresAt",
                    recovery_deadline(now.timestamp_millis()),
                );
                let mut selector = doc! {
                    "rustResume": hash(&resume.key), "rustResumeGeneration":{"$lt":resume.generation}, "rustShellSession":true,
                    "rustNativeExpiresAt":{"$gt":now},
                    "powerboxRequest":{"$exists":false}, "denied":{"$exists":false},
                    "rustEverLoaded":true,
                };
                // A private link can generate a random app identity at each fresh
                // open. Preserve the original one after matching the login and user.
                if row.contains_key("rustOwnerLogin") {
                    selector.insert(
                        "identityId",
                        row.get_str("identityId")
                            .map_err(|_| Error::GrainUnavailable)?,
                    );
                }
                for field in [
                    "_id",
                    "hostId",
                    "grainId",
                    "parentOrigin",
                    "userId",
                    "rustOwnerLogin",
                    "rustRecipientLogin",
                    "hashedToken",
                    "rustSharedLogin",
                    "rustStandaloneLogin",
                ] {
                    selector.insert(
                        field,
                        row.get(field)
                            .cloned()
                            .unwrap_or_else(|| doc! {"$exists":false}.into()),
                    );
                }
                let mut update = Document::new();
                for field in [
                    "rustResumeGeneration",
                    "rustSharedScope",
                    "timestamp",
                    "rustShellLeaseExpires",
                    "rustNativeExpiresAt",
                ] {
                    if let Some(value) = row.remove(field) {
                        update.insert(field, value);
                    }
                }
                let matched = sessions
                    .update_one(selector, doc! {"$set":update})
                    .session(tx)
                    .await
                    .map_err(storage_error("grain_sessions.resume"))?;
                if matched.matched_count != 1 {
                    return Err(Error::GrainUnavailable);
                }
                return Ok(());
            }
            row.insert("rustResume", hash(&resume.key));
        }
        sessions
            .insert_one(row)
            .session(tx)
            .await
            .map_err(storage_error("grain_sessions.insert"))?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn issue_account_session(
        &self,
        token: &str,
        grain_id: &str,
        parent_origin: &str,
    ) -> Result<crate::grain::View, Error> {
        self.open_account_session(token, grain_id, parent_origin, None)
            .await
    }

    pub(crate) async fn open_account_session(
        &self,
        token: &str,
        grain_id: &str,
        parent_origin: &str,
        resume: Option<&Resume>,
    ) -> Result<crate::grain::View, Error> {
        super::writes::retry_aborted(|| {
            self.try_issue_account_session(
                token,
                AccountView {
                    grain_id,
                    parent_origin,
                    resume,
                },
                None,
            )
        })
        .await
    }

    pub async fn issue_provider_session(
        &self,
        token: &str,
        grain_id: &str,
        origin: &str,
        requesters: &[String],
        descriptors: &[String],
    ) -> Result<crate::grain::View, Error> {
        let clauses =
            std::sync::Arc::new(crate::powerbox::descriptor::parse_query(descriptors).await?);
        let query = ProviderQuery {
            packed: descriptors,
            clauses: &clauses,
        };
        super::writes::retry_aborted(|| {
            self.try_issue_account_session(
                token,
                AccountView {
                    grain_id,
                    parent_origin: origin,
                    resume: None,
                },
                Some((requesters, query)),
            )
        })
        .await
    }

    async fn try_issue_account_session(
        &self,
        token: &str,
        view: AccountView<'_>,
        request: Option<(&[String], ProviderQuery<'_>)>,
    ) -> Result<crate::grain::View, Error> {
        self.with_resume_quota(|| self.try_issue_account_session_once(token, view, request))
            .await
    }

    async fn try_issue_account_session_once(
        &self,
        token: &str,
        view: AccountView<'_>,
        request: Option<(&[String], ProviderQuery<'_>)>,
    ) -> Result<crate::grain::View, Error> {
        validate_id(view.grain_id)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let request = if let Some((chain, descriptors)) = request {
                // Recheck each requesting grain under the same login. An ancestor
                // can lose its grant while a nested chooser is open.
                let parent = chain.last().ok_or(Error::GrainUnavailable)?;
                for lease in chain {
                    self.lock_sharing_grain(tx, token, lease, &account.account_id)
                        .await?;
                }
                Some((parent.as_str(), descriptors))
            } else {
                None
            };
            self.insert_account_session(tx, account, token, view, request)
                .await
        }
        .await;
        write.finish(outcome).await
    }

    async fn insert_account_session(
        &self,
        tx: &mut mongodb::ClientSession,
        account: &super::sessions::Account,
        token: &str,
        view: AccountView<'_>,
        request: Option<(&str, ProviderQuery<'_>)>,
    ) -> Result<crate::grain::View, Error> {
        let AccountView {
            grain_id,
            parent_origin,
            resume,
        } = view;
        let grains = self.db.collection::<Document>("grains");
        let mut projection =
            doc! {"userId":1,"identityId":1,"title":1,"appId":1,"packageId":1,"private":1};
        let (grain, request) = if let Some((parent, descriptors)) = request {
            let mut filter = active_grain(grain_id);
            filter.insert("rustPendingUpgrade", doc! {"$exists":false});
            projection.insert("cachedViewInfo.matchRequests", 1);
            // Fence the provider's advertisement through publication of the child lease.
            let mut provider = grains
                .find_one_and_update(filter, doc! {"$inc":{"rustSharingRevision":1}})
                .projection(projection)
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_sessions.powerbox_provider"))?
                .ok_or(Error::GrainUnavailable)?;
            let advertised = provider
                .get_document_mut("cachedViewInfo")
                .ok()
                .and_then(|info| info.remove("matchRequests"));
            let Some(mongodb::bson::Bson::Array(advertised)) = advertised else {
                return Err(Error::GrainUnavailable);
            };
            let matched = Self::hosted_request_info(
                descriptors.packed,
                descriptors.clauses.clone(),
                advertised,
            )
            .await?;
            if matched.is_empty() {
                return Err(Error::GrainUnavailable);
            }
            (provider, Some((parent, matched)))
        } else {
            let grain = grains
                .find_one(active_grain(grain_id))
                .projection(projection)
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_sessions.grain"))?
                .ok_or(Error::GrainUnavailable)?;
            (grain, None)
        };
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::GrainUnavailable)?;
        let owned = owner == account.account_id;
        if owned {
            self.check_grain_quota(tx, account, true).await?;
        }
        let (title, owner_title, recipient_icon, _) = if owned {
            let title = clipped(&string(&grain, "title"), 256, "Untitled grain");
            (title.clone(), title, String::new(), String::new())
        } else {
            self.recipient_grain_display(tx, &account.account_id, &grain)
                .await?
        };
        let package = self
            .grain_session_package(tx, &string(&grain, "appId"), &string(&grain, "packageId"))
            .await?;
        let icon_src = if owned {
            self.package_icon(package.as_ref(), false)
        } else {
            recipient_icon
        };
        let pin_icon_src = self.pin_icon(package.as_ref());
        let identity = self
            .grain_identity(
                tx,
                grain_id,
                owner,
                grain.get_str("identityId").ok(),
                truth(grain.get("private")),
                &account.user,
            )
            .await?;
        let now = DateTime::now();
        grains
            .update_one(doc! {"_id":grain_id}, doc! {"$max":{"lastUsed":now}})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_sessions.touch"))?;
        let (id, login_field) = if owned {
            (format!("ro-{}", secret()?), "rustOwnerLogin")
        } else {
            (format!("rr-{}", secret()?), "rustRecipientLogin")
        };
        let expires = account.expires.min(now.timestamp_millis() + LEASE_MS);
        let id = resume
            .filter(|r| !r.lease.is_empty())
            .map_or(id, |r| r.lease.clone());
        let host = hash(&id);
        let tab = hash(&format!("tab:{id}"));
        let mut row = doc! {
            "_id":&id, "grainId":grain_id, "userId":&account.account_id, "identityId":identity,
            "hostId":&host[..32], "tabId":&tab[..32], "parentOrigin":parent_origin,
            (login_field):hash(token), "timestamp":now.timestamp_millis(), "hasLoaded":false, "rustShellSession":true,
            "rustShellLeaseExpires": expires,
            "rustNativeExpiresAt":DateTime::from_millis(expires),
        };
        if let Some((requester, descriptors)) = request {
            row.insert(
                "powerboxRequest",
                doc! {"requestingSession":requester,"descriptors":descriptors},
            );
        }
        self.save_view(tx, row, resume).await?;
        let origin = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard.replace('*', &format!("ui-{}", &host[..32]))
        );
        let backup_warning = if owned
            && string(&grain, "appId") == "s3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h"
        {
            "Backing up a collection does not back up any of its linked grains, and restoring a collection does not automatically restore its links to grains. Unless your goal is to debug a problem with this collection, downloading a backup will not be very useful."
        } else {
            ""
        };
        Ok(crate::grain::View {
            url: format!("{origin}/_sandstorm-init?sessionid={id}&path=%2F"),
            grain_id: grain_id.to_owned(),
            main_href: self
                .main_url
                .join(&format!("/grain/{grain_id}"))
                .map_err(|_| Error::Unavailable)?
                .to_string(),
            lease: id,
            origin,
            owned,
            owner_title,
            title,
            backup_warning: backup_warning.into(),
            icon_src,
            pin_icon_src,
        })
    }

    pub(super) async fn recipient_grain_display(
        &self,
        tx: &mut mongodb::ClientSession,
        account: &str,
        grain: &Document,
    ) -> Result<(String, String, String, String), Error> {
        let grain_id = grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
        let saved = self.recipient_grain_entry(tx, grain_id, account).await?;
        self.require_account_grain_access(tx, grain_id, account)
            .await?;
        let title = clipped(&shared_title(&saved), 256, "shared grain");
        let upstream = clipped(&string(&saved, "upstreamTitle"), 256, &title);
        let icon = saved
            .get_document("denormalizedGrainMetadata")
            .ok()
            .map(|m| self.icon(&string(m, "appId"), m.get_document("icon").ok(), false))
            .unwrap_or_default();
        Ok((
            title,
            upstream,
            icon,
            clipped(
                &string(&saved, "denormalizedGrainMetadata.appTitle.defaultText"),
                160,
                "",
            ),
        ))
    }

    pub(super) async fn recipient_grain_entry(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        account: &str,
    ) -> Result<Document, Error> {
        super::observation::network_read("apiTokens", "*");
        let tokens = self.db.collection::<Document>("apiTokens");
        let mine =
            doc! {"grainId":grain,"owner.user.accountId":account,"objectId":{"$exists":false}};
        let mut visible = mine.clone();
        visible.insert("trashed", doc! {"$exists":false});
        if let Some(row) = tokens
            .find_one(visible)
            .sort(doc! {"created":1,"_id":1})
            .projection(doc! {"owner.user":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_sessions.recipient_entry"))?
        {
            return at(&row, "owner.user")
                .and_then(|v| v.as_document())
                .cloned()
                .ok_or(Error::GrainUnavailable);
        }
        if tokens
            .find_one(mine)
            .projection(doc! {"_id":1})
            .session(tx)
            .await
            .map_err(storage_error("grain_sessions.recipient_trash"))?
            .is_some()
        {
            return Err(Error::Invalid(
                "Restore this grain from Trash before opening it.",
            ));
        }
        Ok(Document::new()) // Legacy public grain opened by ID.
    }

    #[cfg(test)]
    pub async fn keep_owner_session(
        &self,
        token: &str,
        id: &str,
        grain: &str,
    ) -> Result<Option<String>, Error> {
        self.renew_account_session(token, id, grain, true, None)
            .await
    }

    #[cfg(test)]
    pub async fn keep_recipient_session(
        &self,
        token: &str,
        id: &str,
        grain: &str,
    ) -> Result<Option<String>, Error> {
        self.renew_account_session(token, id, grain, false, None)
            .await
    }

    pub(crate) async fn renew_account_session(
        &self,
        token: &str,
        id: &str,
        grain: &str,
        owned: bool,
        generation: Option<u32>,
    ) -> Result<Option<String>, Error> {
        let account = self.authorize(token).await?;
        let mut snapshot = self.gateway_snapshot().await?;
        let mut filter = active_grain(grain);
        let binding = if owned {
            filter.insert("userId", &account.account_id);
            "rustOwnerLogin"
        } else {
            filter.insert("userId", doc! {"$ne":&account.account_id});
            self.require_account_grain_access(&mut snapshot, grain, &account.account_id)
                .await?;
            self.recipient_grain_entry(&mut snapshot, grain, &account.account_id)
                .await?;
            "rustRecipientLogin"
        };
        let row = self
            .db
            .collection::<Document>("grains")
            .find_one(filter)
            .projection(doc! {"userId":1})
            .session(&mut snapshot)
            .await
            .map_err(storage_error("grain_sessions.renew_grain"))?
            .ok_or(Error::GrainUnavailable)?;
        let owner = row.get_str("userId").map_err(|_| Error::GrainUnavailable)?;
        let storage_owner = self
            .quotas_configured(&mut snapshot)
            .await?
            .then(|| owner.to_owned());
        let now = DateTime::now();
        let millis = now.timestamp_millis();
        let expires = (millis + LEASE_MS).min(account.expires);
        let renewed = self.db.collection::<Document>("sessions")
            .update_one(doc! {"_id":id,"grainId":grain,"userId":&account.account_id,"rustShellSession":true,(binding):hash(token),
                "rustResumeGeneration":generation, "denied":{"$exists":false},"rustShellLeaseExpires":{"$gt":millis}},
                renew_view(millis, expires, false))
            .await.map_err(storage_error("grain_sessions.renew"))?;
        if renewed.matched_count != 1 {
            return Err(Error::GrainUnavailable);
        }
        self.record_session_activity(grain, Some(&account.account_id), now)
            .await;
        Ok(storage_owner)
    }

    // Called only after a failed heartbeat. A suspended host can wake with
    // an intact socket but an expired lease. Require a new authorized open.
    pub(crate) async fn expired_recoverable_view(&self, id: &str, generation: u32) -> bool {
        let now = DateTime::now();
        self.db
            .collection::<Document>("sessions")
            .find_one(doc! {
                "_id": id, "rustResumeGeneration":generation, "rustEverLoaded":true,
                "rustShellLeaseExpires":{"$lte":now.timestamp_millis()},
                "rustNativeExpiresAt":{"$gt":now}, "denied":{"$exists":false},
            })
            .projection(doc! {"_id":1})
            .await
            .is_ok_and(|row| row.is_some())
    }

    pub async fn session_response(&self, id: &str, webkey_hash: Option<&str>) -> Result<(), Error> {
        let mut query = doc! {"_id":id, "rustShellSession":true};
        if let Some(hash) = webkey_hash {
            query.insert("hashedToken", hash);
        } else {
            query.insert(
                "$or",
                [
                    doc! {"rustOwnerLogin":{"$exists":true}},
                    doc! {"rustRecipientLogin":{"$exists":true}},
                ],
            );
        }
        let mut health = self.grain_session_changes.subscribe();
        let mut row_changes = self.session_readiness.subscribe(id);
        loop {
            let before = *health.borrow_and_update();
            if !before.ready {
                return Err(Error::Unavailable);
            }
            row_changes.changes.borrow_and_update();
            let row = self
                .db
                .collection::<Document>("sessions")
                .find_one(query.clone())
                .projection(
                    doc! {"denied":1,"hasLoaded":1,"rustOpenFailed":1,"rustShellLeaseExpires":1},
                )
                .await
                .map_err(storage_error("grain_sessions.response"))?
                .ok_or(Error::GrainUnavailable)?;
            let until = super::presentation::millis(row.get("rustShellLeaseExpires"))
                .ok_or(Error::GrainUnavailable)?;
            let remaining = until.saturating_sub(DateTime::now().timestamp_millis());
            if remaining <= 0 {
                return Err(Error::GrainUnavailable);
            }
            if health.borrow().epoch != before.epoch {
                continue;
            }
            if truth(row.get("denied")) {
                return Err(Error::GrainUnavailable);
            }
            match row.get_str("rustOpenFailed") {
                Ok("devAppNotMounted") => return Err(Error::DevAppNotMounted),
                Ok("appNotInstalled") => return Err(Error::AppNotInstalled),
                _ => {}
            }
            if truth(row.get("rustOpenFailed")) {
                return Err(Error::GrainUnavailable);
            }
            if truth(row.get("hasLoaded")) {
                return Ok(());
            }
            tokio::select! {
                changed = health.changed() => changed.map_err(|_| Error::Unavailable)?,
                changed = row_changes.changes.changed() => changed.map_err(|_| Error::Unavailable)?,
                _ = tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)) => {},
            }
        }
    }

    #[cfg(test)]
    pub async fn discard_shared_session(&self, id: &str, webkey_hash: &str) -> Result<(), Error> {
        self.release_shared_session(id, webkey_hash, None).await
    }
    pub(crate) async fn release_shared_session(
        &self,
        id: &str,
        webkey_hash: &str,
        generation: Option<u32>,
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .delete_one(doc! {"_id":id,"rustResumeGeneration":generation,"rustShellSession":true,"hashedToken":webkey_hash})
            .await
            .map_err(storage_error("grain_sessions.discard_shared"))?;
        Ok(())
    }

    pub async fn end_previous_native_sessions(&self) -> Result<(), Error> {
        while super::writes::retry_aborted(|| self.close_previous_native_batch()).await? {}
        Ok(())
    }

    #[cfg(test)]
    pub async fn discard_account_session(&self, id: &str) -> Result<(), Error> {
        self.release_account_session(id, None).await
    }
    pub(crate) async fn release_account_session(
        &self,
        id: &str,
        generation: Option<u32>,
    ) -> Result<(), Error> {
        self.close_session_tree(doc! {"_id":id, "rustResumeGeneration":generation, "rustShellSession":true,"$or":[{"rustOwnerLogin":{"$exists":true}},{"rustRecipientLogin":{"$exists":true}}]}).await
    }
}

#[derive(serde::Deserialize, PartialEq, Eq)]
pub struct Command {
    #[serde(default, alias = "args")]
    pub argv: Vec<String>,
    #[serde(rename = "deprecatedExecutablePath", alias = "executablePath", default)]
    pub executable: String,
    #[serde(default)]
    pub environ: Vec<Environment>,
}
impl Command {
    pub(super) fn read(row: &Document) -> Result<Self, mongodb::bson::error::Error> {
        let mut row = row.clone();
        // Some classic manifests contain both names. The modern field takes precedence.
        for (old, new) in [
            ("args", "argv"),
            ("executablePath", "deprecatedExecutablePath"),
        ] {
            if row.contains_key(new) {
                row.remove(old);
            }
        }
        mongodb::bson::deserialize_from_document(row)
    }
}

#[derive(serde::Deserialize, PartialEq, Eq)]
pub struct Environment {
    pub key: String,
    pub value: String,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRequest {
    pub requesting_session: String,
    pub descriptors: Vec<String>,
}
#[derive(PartialEq, Eq)]
pub struct GrainStart {
    pub generation: u32,
    pub grain: String,
    pub owner: String,
    pub package: String,
    pub dev: bool,
    pub mount_proc: bool,
    pub command: Command,
}
pub(crate) struct BearerAdmission {
    watch: std::sync::Weak<super::NetworkWatch>,
    saw_first_use: bool,
    until: i64,
    changes: tokio::sync::watch::Receiver<super::Observation>,
    epoch: u64,
}

pub(crate) struct SessionProof {
    saw_first_use: bool,
    pub info: Document,
    pub mask: Vec<bool>,
    until: i64,
    watch: std::sync::Arc<super::NetworkWatch>,
    changes: tokio::sync::watch::Receiver<super::Observation>,
    epoch: u64,
}

impl SessionProof {
    pub(crate) fn bearer_admission(&self) -> BearerAdmission {
        BearerAdmission {
            watch: std::sync::Arc::downgrade(&self.watch),
            saw_first_use: self.saw_first_use,
            until: self.until,
            changes: self.changes.clone(),
            epoch: self.epoch,
        }
    }
}

pub struct AppLaunch {
    pub(super) view_generation: ViewGeneration,
    pub start: GrainStart,
    pub request: Option<ProviderRequest>,
    pub(super) account: Option<String>,
    pub(super) principal: Principal,
    pub identity: Option<Vec<u8>>,
    pub tab: Vec<u8>,
    pub profile: Option<crate::read_model::Profile>,
    pub parent: Option<String>,
    pub expires: i64,
}
pub(super) fn unhex(value: &str, bytes: usize) -> Result<Vec<u8>, Error> {
    if value.len() != bytes * 2 || !value.is_ascii() {
        return Err(Error::GrainUnavailable);
    }
    (0..bytes)
        .map(|i| {
            u8::from_str_radix(&value[2 * i..2 * i + 2], 16).map_err(|_| Error::GrainUnavailable)
        })
        .collect()
}
impl AppLaunch {
    pub(crate) fn session_identity(&self) -> Option<super::IdentityGrant> {
        let account = self.account.as_ref()?;
        let grain = &self.start.grain;
        let mut requirements = vec![doc! {"permissionsHeld":{"accountId":account,"grainId":grain}}];
        if let Principal::Token(id) = &self.principal {
            requirements.push(doc! {"permissionsHeld":{"tokenId":id,"grainId":grain}});
        }
        Some(super::IdentityGrant {
            source: super::app_services::GrantSource::Session,
            account: account.clone(),
            template: doc! {"frontendRef":{"identity":account},"requirements":requirements},
        })
    }
    pub(crate) fn write_powerbox_requirement(
        &self,
        bits: &[bool],
        mut out: crate::sandstorm_capnp::supervisor_capnp::membrane_requirement::permissions_held::Builder<'_>,
    ) {
        out.set_grain_id(&self.start.grain);
        match &self.principal {
            Principal::Account(id) => out.set_account_id(id),
            Principal::Token(id) => out.set_token_id(id),
        }
        let mut permissions = out.init_permissions(bits.len() as u32);
        for (i, bit) in bits.iter().enumerate() {
            permissions.set(i as u32, *bit);
        }
    }

    pub fn powerbox_requirement(&self, permissions: &[bool]) -> Document {
        let mut held = doc! {"grainId": &self.start.grain, "permissions": permissions.to_vec()};
        match &self.principal {
            Principal::Account(id) => held.insert("accountId", id),
            Principal::Token(id) => held.insert("tokenId", id),
        };
        doc! {"permissionsHeld": held}
    }
}
pub(super) struct Authority {
    pub(super) row: Document,
    pub(super) account: Option<super::sessions::Account>,
    pub(super) grain: Document,
    pub(super) principal: Principal,
    pub(super) until: i64,
}
impl Authority {
    fn identity(&self) -> Result<Option<Vec<u8>>, Error> {
        self.account
            .as_ref()
            .map(|_| unhex(&string(&self.row, "identityId"), 32))
            .transpose()
    }
}
impl Repository {
    pub(super) async fn session_authority(
        &self,
        tx: &mut mongodb::ClientSession,
        id: &str,
    ) -> Result<Authority, Error> {
        let now = DateTime::now().timestamp_millis();
        let shared = id.starts_with("rs-");
        let owner = id.starts_with("ro-");
        let field = if shared {
            "rustSharedLogin"
        } else if owner {
            "rustOwnerLogin"
        } else if id.starts_with("rr-") {
            "rustRecipientLogin"
        } else {
            return Err(Error::GrainUnavailable);
        };
        let mut selector = doc! {"_id":id,"rustShellSession":true,"rustShellLeaseExpires":{"$gt":now},"denied":{"$exists":false}};
        if shared {
            selector.insert("rustSharedScope", doc! {"$type":"string"});
            selector.insert("hashedToken", doc! {"$type":"string"});
        } else {
            selector.insert("hashedToken", doc! {"$exists":false});
        }
        let row = self
            .db
            .collection::<Document>("sessions")
            .find_one(selector)
            .session(&mut *tx)
            .await
            .map_err(storage_error("gateway.session"))?
            .ok_or(Error::GrainUnavailable)?;
        let account = if shared && !row.contains_key("userId") {
            if row.contains_key("identityId") || row.contains_key(field) {
                return Err(Error::GrainUnavailable);
            }
            if !self.guests_allowed(tx).await? {
                return Err(Error::GuestAccessDisabled);
            }
            None
        } else {
            let actor = row.get_str("userId").map_err(|_| Error::GrainUnavailable)?;
            super::observation::network_read("users", actor);
            super::observation::network_read(
                "rustShellLinkedSessions",
                row.get_str(field).map_err(|_| Error::Unauthorized)?,
            );
            let link = self
            .db
            .collection::<Document>("rustShellLinkedSessions")
            .find_one(
                doc! {"_id":row.get_str(field).map_err(|_|Error::Unauthorized)?,"accountId":actor},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("gateway.login"))?
            .ok_or(Error::Unauthorized)?;
            let user = self
                .db
                .collection::<Document>("users")
                .find_one(doc! {"_id":actor,"suspended":{"$exists":false}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("gateway.account"))?
                .ok_or(Error::Unauthorized)?;
            Some(self.account_from_documents(&link, user)?)
        };
        let grain_id = row
            .get_str("grainId")
            .map_err(|_| Error::GrainUnavailable)?;
        super::observation::network_read("grains", grain_id);
        let mut filter = active_grain(grain_id);
        let principal = if shared {
            self.bearer_principal(
                tx,
                row.get_str("hashedToken")
                    .map_err(|_| Error::GrainUnavailable)?,
            )
            .await?
        } else {
            let actor = &account.as_ref().ok_or(Error::Unauthorized)?.account_id;
            if owner {
                filter.insert("userId", actor);
                filter.insert(
                    "identityId",
                    row.get_str("identityId")
                        .map_err(|_| Error::GrainUnavailable)?,
                );
            } else {
                filter.insert("userId", doc! {"$ne":actor});
                self.recipient_grain_entry(tx, grain_id, actor).await?;
            }
            Principal::Account(actor.clone())
        };
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(filter)
            .session(&mut *tx)
            .await
            .map_err(storage_error("gateway.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        let mut until = account.as_ref().map_or(i64::MAX, |a| a.expires).min(
            super::presentation::millis(row.get("rustShellLeaseExpires"))
                .ok_or(Error::GrainUnavailable)?,
        );
        if id.starts_with("rs-standalone-") {
            until = until.min(self.standalone_lease_deadline(tx, &row).await?);
        }
        Ok(Authority {
            row,
            account,
            grain,
            principal,
            until,
        })
    }
    pub(super) async fn gateway_snapshot(&self) -> Result<mongodb::ClientSession, Error> {
        self.db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("gateway.snapshot"))
    }
    pub(crate) async fn is_standalone_domain(&self, hostname: &str) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<Document>("standaloneDomains")
            .find_one(doc! {"_id":hostname})
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("gateway.standalone"))?
            .is_some())
    }

    pub(crate) async fn standalone_token(&self, host: &str) -> Result<Option<String>, Error> {
        let row = self
            .db
            .collection::<Document>("standaloneDomains")
            .find_one(doc! {"_id":host})
            .projection(doc! {"token":1})
            .await
            .map_err(storage_error("gateway.standalone_token"))?;
        Ok(row.and_then(|r| {
            r.get_str("token")
                .ok()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        }))
    }

    /// Resolve a public mailbox without loading the grain command or starting a supervisor.
    pub(crate) async fn mailbox_grain(&self, public_id: &str) -> Result<(String, String), Error> {
        let row = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"publicId":public_id})
            .projection(doc! {"userId":1,"trashed":1,"suspended":1,"rustPendingUpgrade":1})
            .await
            .map_err(storage_error("mail.recipient"))?
            .ok_or(Error::GrainUnavailable)?;
        if super::inbound_mail::paused(&row) {
            return Err(Error::Unavailable);
        }
        Ok((
            row.get_str("_id")
                .map_err(|_| Error::Unavailable)?
                .to_owned(),
            row.get_str("userId")
                .map_err(|_| Error::Unavailable)?
                .to_owned(),
        ))
    }

    pub(crate) async fn published_grain(&self, public_id: &str) -> Result<GrainStart, Error> {
        self.with_resume_quota(|| self.published_grain_once(public_id))
            .await
    }

    async fn published_grain_once(&self, public_id: &str) -> Result<GrainStart, Error> {
        let mut tx = self.gateway_snapshot().await?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(active_grain_by("publicId", public_id))
            .projection(doc! {"userId":1,"appId":1,"packageId":1,"rustPendingUpgrade":1,"rustUpgradeGeneration":1})
            .session(&mut tx)
            .await
            .map_err(storage_error("gateway.published_grain"))?
            .ok_or(Error::GrainUnavailable)?;
        self.grain_start(&mut tx, &grain).await
    }

    /// A cached supervisor is tied to this public ID and this incarnation of the grain.
    pub(crate) async fn publisher_current(
        &self,
        public_id: &str,
        launch: &GrainStart,
    ) -> Result<bool, Error> {
        let mut query = active_grain(&launch.grain);
        query.extend(doc! {"publicId":public_id, "userId":&launch.owner, "rustPendingUpgrade":{"$exists":false}});
        let row = self
            .db
            .collection::<Document>("grains")
            .find_one(query)
            .projection(doc! {"rustUpgradeGeneration":1})
            .await
            .map_err(storage_error("gateway.publisher_current"))?;
        let generation = row
            .as_ref()
            .map(super::installation_upgrade::upgrade_generation)
            .transpose()?;
        Ok(generation == Some(launch.generation))
    }

    pub(super) async fn grain_start(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &Document,
    ) -> Result<GrainStart, Error> {
        Ok(self.grain_start_for_view(tx, grain).await?.0)
    }

    pub(super) async fn grain_start_for_view(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &Document,
    ) -> Result<(GrainStart, ViewGeneration), Error> {
        if grain.contains_key("rustPendingUpgrade") {
            return Err(Error::Invalid(
                "The grain is being upgraded. Try again shortly.",
            ));
        }
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::GrainUnavailable)?;
        self.check_start_quota(tx, owner).await?;
        let dev = self.view_dev_package(tx, &string(grain, "appId")).await?;
        let version = ViewGeneration::new(grain, dev);
        let is_dev = version.dev.is_some();
        let installed;
        let pkg = match &version.dev {
            Some(pkg) => pkg,
            None => {
                // Historical development grains may omit packageId. spk dev
                // otherwise records its dev-XXXXXX mount directory as the ID.
                let package = grain
                    .get_str("packageId")
                    .map_err(|_| Error::DevAppNotMounted)?;
                installed = self
                    .db
                    .collection::<Document>("packages")
                    .find_one(doc! {"_id":package,"status":"ready"})
                    .projection(doc! {"manifest.continueCommand":1})
                    .session(tx)
                    .await
                    .map_err(storage_error("gateway.package"))?
                    .ok_or_else(|| {
                        if package.starts_with("dev-") {
                            Error::DevAppNotMounted
                        } else {
                            Error::AppNotInstalled
                        }
                    })?;
                &installed
            }
        };
        let command = pkg
            .get_document("manifest")
            .and_then(|m| m.get_document("continueCommand"))
            .map_err(|_| Error::Invalid("Package has no continue command."))?;
        let start = GrainStart {
            generation: super::installation_upgrade::upgrade_generation(grain)?,
            grain: string(grain, "_id"),
            owner: owner.to_owned(),
            package: super::dev_packages::package_id(pkg)?.to_owned(),
            dev: is_dev,
            mount_proc: is_dev && truth(pkg.get("mountProc")),
            command: Command::read(command)
                .map_err(|_| Error::Invalid("Invalid continue command."))?,
        };
        Ok((start, version))
    }
    pub async fn app_launch(&self, id: &str, base: &str) -> Result<AppLaunch, Error> {
        self.with_resume_quota(|| self.app_launch_once(id, base))
            .await
    }

    async fn app_launch_once(&self, id: &str, base: &str) -> Result<AppLaunch, Error> {
        let mut tx = self.gateway_snapshot().await?;
        let authority = self.session_authority(&mut tx, id).await?;
        let identity = authority.identity()?;
        let Authority {
            row,
            account,
            grain,
            principal,
            until: mut expires,
        } = authority;
        if !id.starts_with("ro-") {
            Box::pin(self.effective_permissions(
                &mut tx,
                &string(&grain, "_id"),
                principal.clone(),
                0,
                &mut expires,
            ))
            .await?;
        }
        let origin = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard
                .replace('*', &format!("ui-{}", string(&row, "hostId")))
        );
        if base != origin {
            return Err(Error::GrainUnavailable);
        }
        let (start, view_generation) = self.grain_start_for_view(&mut tx, &grain).await?;
        let request = row
            .get("powerboxRequest")
            .cloned()
            .map(mongodb::bson::deserialize_from_bson)
            .transpose()
            .map_err(|_| Error::GrainUnavailable)?;
        Ok(AppLaunch {
            request,
            start,
            view_generation,
            account: account.as_ref().map(|a| a.account_id.clone()),
            principal,
            identity,
            tab: unhex(&string(&row, "tabId"), 16)?,
            profile: account.map(|account| crate::read_model::Profile {
                picture_url: self.canonical_picture(&account.user, 256),
                ..self.profile_projection(&account.user)
            }),
            parent: Some(string(&row, "parentOrigin")),
            expires,
        })
    }
    /// The backend has returned a session. Commit first use before exposing it to
    /// the gateway. The ongoing session proof remains responsible for revocation.
    pub(crate) async fn admit_gateway_bearer(
        &self,
        id: &str,
        launch: &AppLaunch,
        info: &Document,
        mask: &[bool],
        proof: &BearerAdmission,
    ) -> Result<(), Error> {
        let Principal::Token(_) = &launch.principal else {
            return Ok(());
        };
        let mut changes = proof.changes.clone();
        let current = *changes.borrow();
        if !current.ready || current.epoch != proof.epoch {
            return Err(Error::GrainUnavailable);
        }
        if !changes.has_changed().map_err(|_| Error::GrainUnavailable)? {
            if proof.until <= DateTime::now().timestamp_millis() {
                return Err(Error::GrainUnavailable);
            }
            if !proof.saw_first_use {
                return Ok(());
            }
        }
        // As in stable_proof, discard a snapshot invalidated while it was being
        // read. A hard revocation ends this backend session even after a regrant.
        for _ in 0..4 {
            let before = *changes.borrow_and_update();
            if !before.ready || before.epoch != proof.epoch {
                return Err(Error::GrainUnavailable);
            }
            let committed_watch = super::writes::retry_aborted(|| async {
                let mut tx = self
                    .db
                    .client()
                    .start_session()
                    .await
                    .map_err(storage_error("gateway.admit"))?;
                tx.start_transaction()
                    .read_concern(mongodb::options::ReadConcern::snapshot())
                    .await
                    .map_err(storage_error("gateway.admit"))?;
                let ((current, until, _), unused) = super::shared_links::gateway_first_uses(
                    &launch.principal,
                    Box::pin(self.gateway_permissions_in(&mut tx, id, launch, info, mask.len())),
                )
                .await?;
                if current != mask {
                    return Err(Error::GrainUnavailable);
                }
                self.consume_first_uses(&mut tx, unused).await?;
                if changes.borrow().epoch != proof.epoch
                    || until <= DateTime::now().timestamp_millis()
                {
                    return Err(Error::GrainUnavailable);
                }
                if changes.has_changed().map_err(|_| Error::GrainUnavailable)? {
                    tx.abort_transaction()
                        .await
                        .map_err(storage_error("gateway.admit"))?;
                    return Ok(None);
                }
                let watch = proof.watch.upgrade().ok_or(Error::GrainUnavailable)?;
                super::writes::commit_once_more_if_unknown(&mut tx).await?;
                Ok(Some(watch))
            })
            .await?;
            if let Some(watch) = committed_watch {
                // Let the bound observer replace its pre-admission deadline
                // immediately, without waiting for Mongo change-stream delivery.
                watch.changes.send_modify(|_| {});
                return Ok(());
            }
        }
        Err(Error::Unavailable)
    }

    pub async fn gateway_permissions(
        &self,
        id: &str,
        launch: &AppLaunch,
        info: &Document,
        width: usize,
    ) -> Result<(Vec<bool>, i64), Error> {
        let mut tx = self.gateway_snapshot().await?;
        let (mask, until, _) = self
            .gateway_permissions_in(&mut tx, id, launch, info, width)
            .await?;
        Ok((mask, until))
    }

    pub(super) async fn gateway_permissions_in(
        &self,
        tx: &mut mongodb::ClientSession,
        id: &str,
        launch: &AppLaunch,
        info: &Document,
        width: usize,
    ) -> Result<(Vec<bool>, i64, Option<Document>), Error> {
        if !self.grain_session_changes.borrow().ready {
            return Err(Error::Unavailable);
        }
        let (grain, account, principal, mut until) = if launch.parent.is_some() {
            let authority = self.session_authority(tx, id).await?;
            if authority.identity()? != launch.identity {
                return Err(Error::GrainUnavailable);
            }
            (
                authority.grain,
                authority.account.map(|a| a.user),
                authority.principal,
                authority.until,
            )
        } else {
            let (grant, grain, user) = self.api_authority(tx, id).await?;
            (
                grain,
                user,
                Principal::Token(id.to_owned()),
                grant.deadline().min(launch.expires),
            )
        };
        if string(&grain, "_id") != launch.start.grain
            || string(&grain, "userId") != launch.start.owner
            || account.as_ref().and_then(|a| a.get_str("_id").ok()) != launch.account.as_deref()
            || principal != launch.principal
        {
            return Err(Error::GrainUnavailable);
        }
        launch.view_generation.check_grain(&grain)?;
        self.check_view_dev_package(tx, &launch.view_generation)
            .await?;
        let mask = if launch.parent.is_some() && id.starts_with("ro-") {
            vec![true; width]
        } else {
            for key in ["permissions", "roles"] {
                if width > 0 && at(&grain, &format!("cachedViewInfo.{key}")) != info.get(key) {
                    return Err(Error::GrainUnavailable);
                }
            }
            Box::pin(self.effective_permissions(
                tx,
                &launch.start.grain,
                principal,
                width,
                &mut until,
            ))
            .await?
        };
        if until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        Ok((mask, until, account))
    }
    // Keep the dependencies of the basic-access check while the backend supplies
    // ViewInfo. The full permission proof takes over before a session is exposed.
    async fn watch_launch<E, F, Fut>(
        &self,
        id: &str,
        load: F,
    ) -> Result<(AppLaunch, SessionProof), E>
    where
        E: From<Error>,
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<(AppLaunch, i64), E>>,
    {
        let watch = self.network_watch(Some(id));
        let mut changes = watch.changes.subscribe();
        let epoch = changes.borrow().epoch;
        let (launch, until) = watch.stable_read(&mut changes, epoch, load).await?;
        Ok((
            launch,
            SessionProof {
                watch,
                changes,
                epoch,
                until,
                info: Document::new(),
                mask: Vec::new(),
                saw_first_use: false,
            },
        ))
    }

    pub(crate) async fn observed_api_launch(
        &self,
        hash: &str,
    ) -> Result<(AppLaunch, SessionProof), super::ApiOpenError> {
        self.watch_launch(hash, || self.api_launch_with_deadline(hash))
            .await
    }

    pub(crate) async fn observed_app_launch(
        &self,
        id: &str,
        base: &str,
    ) -> Result<(AppLaunch, SessionProof), Error> {
        self.watch_launch(id, || async {
            let launch = self.app_launch(id, base).await?;
            let until = launch.expires;
            Ok((launch, until))
        })
        .await
    }

    pub(crate) async fn session_proof(
        &self,
        id: &str,
        launch: &AppLaunch,
        info: Document,
        width: usize,
    ) -> Result<SessionProof, Error> {
        let watch = self.network_watch(Some(id));
        let mut changes = watch.changes.subscribe();
        let epoch = changes.borrow().epoch;
        let ((mask, until), first_uses) = watch
            .stable_proof(&mut changes, || {
                super::shared_links::gateway_first_uses(
                    &launch.principal,
                    Box::pin(self.gateway_permissions(id, launch, &info, width)),
                )
            })
            .await?;
        if changes.borrow().epoch != epoch {
            return Err(Error::GrainUnavailable);
        }
        Ok(SessionProof {
            saw_first_use: !first_uses.is_empty(),
            info,
            mask,
            until,
            watch,
            changes,
            epoch,
        })
    }

    pub(crate) async fn app_revoked(&self, id: &str, launch: &AppLaunch, mut proof: SessionProof) {
        loop {
            let remaining = proof
                .until
                .saturating_sub(DateTime::now().timestamp_millis());
            if remaining <= 0 {
                return;
            }
            let deadline = tokio::time::Duration::from_millis(remaining as u64);
            let verify_change = async {
                proof.changes.changed().await.ok()?;
                let state = *proof.changes.borrow_and_update();
                if !state.ready || state.epoch != proof.epoch {
                    return None;
                }
                let until = proof
                    .watch
                    .stable_read(&mut proof.changes, proof.epoch, || async {
                        let (current, until) = Box::pin(self.gateway_permissions(
                            id,
                            launch,
                            &proof.info,
                            proof.mask.len(),
                        ))
                        .await?;
                        if current != proof.mask {
                            return Err(Error::GrainUnavailable);
                        }
                        Ok(until)
                    })
                    .await
                    .ok()?;
                (proof.changes.borrow().epoch == proof.epoch).then_some(until)
            };
            match tokio::time::timeout(deadline, verify_change).await {
                Ok(Some(until)) => proof.until = until,
                _ => return,
            }
        }
    }
    /// Validate the frame origin before replacing a prior attempt. This check
    /// also covers failures in app_launch before it can return an AppLaunch.
    pub(crate) async fn begin_browser_open(&self, id: &str, base: &str) -> Result<String, Error> {
        if !["ro-", "rr-", "rs-"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        {
            return Err(Error::GrainUnavailable);
        }
        let sessions = self.db.collection::<Document>("sessions");
        // Build the same origin as app_launch from the stored host ID. Match
        // it in the update so a rejected request cannot rearm the real frame.
        let template = format!("{}://{}", self.main_url.scheme(), self.wildcard);
        let selector = doc! {
            "_id":id,"rustShellSession":true,"rustShellLeaseExpires":{"$gt":DateTime::now().timestamp_millis()},
            "hostId":{"$type":"string"},
            "$expr":{"$eq":[{"$literal":base},{"$replaceAll":{
                "input":{"$literal":template},"find":"*","replacement":{"$concat":["ui-","$hostId"]}
            }}]}
        };
        let attempt = secret()?;
        let result = sessions
            .update_one(
                selector,
                doc! {
                    "$set":{"rustOpenAttempt":&attempt,"hasLoaded":false},
                    "$unset":{"rustOpenFailed":""}
                },
            )
            .await
            .map_err(storage_error("grain_sessions.open_attempt"))?;
        if result.matched_count == 0 {
            return Err(Error::GrainUnavailable);
        }
        Ok(attempt)
    }

    pub(crate) async fn finish_browser_open(
        &self,
        id: &str,
        attempt: &str,
        outcome: Result<(), Error>,
    ) -> Result<(), Error> {
        // Keep cancellation, access failures and internal errors generic.
        let result = match outcome {
            Ok(()) => doc! {"hasLoaded":true,"rustEverLoaded":true,
            "rustNativeExpiresAt":{"$cond":["$rustResume",
                recovery_deadline(DateTime::now().timestamp_millis()), "$rustNativeExpiresAt"]}},
            Err(Error::AppNotInstalled) => doc! {"rustOpenFailed":"appNotInstalled"},
            Err(Error::DevAppNotMounted) => doc! {"rustOpenFailed":"devAppNotMounted"},
            Err(_) => doc! {"rustOpenFailed":true},
        };
        self.db
            .collection::<Document>("sessions")
            .update_one(
                doc! {"_id":id,"rustOpenAttempt":attempt},
                vec![doc! {"$set":result}, doc! {"$unset":"rustOpenAttempt"}],
            )
            .await
            .map_err(storage_error("grain_sessions.open_result"))?;
        Ok(())
    }

    pub fn session_view_info(view: capnp::dynamic_struct::Reader<'_>) -> capnp::Result<Document> {
        super::package_manifest::structure(view)
    }
    pub async fn store_session_view(
        &self,
        id: &str,
        info: &Document,
        mask: &[bool],
    ) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"viewInfo":info,"permissions":mask.to_vec()}},
            )
            .await
            .map_err(storage_error("grain_sessions.view_info"))?;
        Ok(())
    }
}
