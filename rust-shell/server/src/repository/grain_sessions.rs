//! Account sessions use the owner router for owners and the gateway permission observer for recipients.
use super::{
    grain_management::validate_id,
    hash,
    login::secret,
    presentation::{at, clipped, shared_title, string, truth},
    storage_error, Error, Repository,
};
use mongodb::bson::{doc, DateTime, Document};

impl Repository {
    pub async fn issue_account_session(
        &self,
        token: &str,
        grain_id: &str,
        parent_origin: &str,
    ) -> Result<crate::grain::View, Error> {
        super::writes::retry_aborted(|| {
            self.try_issue_account_session(token, grain_id, parent_origin)
        })
        .await
    }

    async fn try_issue_account_session(
        &self,
        token: &str,
        grain_id: &str,
        parent_origin: &str,
    ) -> Result<crate::grain::View, Error> {
        validate_id(grain_id)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = self
            .insert_account_session(tx, account, token, grain_id, parent_origin)
            .await;
        write.finish(outcome).await
    }

    async fn insert_account_session(
        &self,
        tx: &mut mongodb::ClientSession,
        account: &super::sessions::Account,
        token: &str,
        grain_id: &str,
        parent_origin: &str,
    ) -> Result<crate::grain::View, Error> {
        let grains = self.db.collection::<Document>("grains");
        let grain = grains
            .find_one(doc! {"_id":grain_id, "trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(
                doc! {"userId":1,"identityId":1,"title":1,"appId":1,"packageId":1,"private":1},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_sessions.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::GrainUnavailable)?;
        let owned = owner == account.account_id;
        let (title, owner_title, icon_src) = if owned {
            self.check_grain_quota(tx, account, true).await?;
            let package = self
                .db
                .collection::<Document>("packages")
                .find_one(doc! {"_id": string(&grain,"packageId")})
                .projection(doc! {"manifest.metadata.icons":1, "appId":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_sessions.icon"))?;
            let title = clipped(&string(&grain, "title"), 256, "Untitled grain");
            (
                title.clone(),
                title,
                self.package_icon(package.as_ref(), false),
            )
        } else {
            let saved = self
                .recipient_grain_entry(tx, grain_id, &account.account_id)
                .await?;
            self.require_account_grain_access(tx, grain_id, &account.account_id)
                .await?;
            let title = clipped(&shared_title(&saved), 256, "shared grain");
            let upstream = clipped(&string(&saved, "upstreamTitle"), 256, &title);
            let icon = saved
                .get_document("denormalizedGrainMetadata")
                .ok()
                .map(|m| self.icon(&string(m, "appId"), m.get_document("icon").ok(), false))
                .unwrap_or_default();
            (title, upstream, icon)
        };
        let identity = self
            .grain_identity(
                tx,
                grain_id,
                owner,
                grain.get_str("identityId").ok(),
                truth(grain.get("private")),
                account,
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
            (secret()?, "rustRecipientLogin")
        };
        let expires = account.expires.min(now.timestamp_millis() + 45000);
        let host = hash(&id);
        let tab = hash(&format!("tab:{id}"));
        self.db.collection::<Document>("sessions").insert_one(doc! {
                "_id":&id, "grainId":grain_id, "userId":&account.account_id, "identityId":identity,
                "hostId":&host[..32], "tabId":&tab[..32], "parentOrigin":parent_origin,
                (login_field):hash(token), "timestamp":now.timestamp_millis(), "hasLoaded":false, "rustShellSession":true,
                "rustShellLeaseExpires": expires,
                "rustNativeExpiresAt":DateTime::from_millis(expires),
            }).session(&mut *tx).await.map_err(storage_error("grain_sessions.insert"))?;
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
        })
    }

    pub(super) async fn recipient_grain_entry(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        account: &str,
    ) -> Result<Document, Error> {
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

    pub async fn keep_owner_session(
        &self,
        token: &str,
        id: &str,
        grain: &str,
    ) -> Result<(), Error> {
        let account = self.authorize(token).await?;
        let owner = doc! {"_id":grain,"userId":&account.account_id,
        "suspended":{"$exists":false},"trashed":{"$exists":false}};
        if self
            .db
            .collection::<Document>("grains")
            .find_one(owner)
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("grain_sessions.renew_owner"))?
            .is_none()
        {
            return Err(Error::GrainUnavailable);
        }
        let now = DateTime::now().timestamp_millis();
        let expires = (now + 45000).min(account.expires);
        let result = self
            .db
            .collection::<Document>("sessions")
            .update_one(
                doc! {"_id":id,"grainId":grain,"userId":account.account_id,"rustShellSession":true,"rustOwnerLogin":hash(token),
                "denied":{"$exists":false},"rustShellLeaseExpires":{"$gt":now}},
                doc! {"$set":{"timestamp":now,"rustShellLeaseExpires":expires,"rustNativeExpiresAt":DateTime::from_millis(expires)}},
            )
            .await
            .map_err(storage_error("grain_sessions.renew"))?;
        if result.matched_count == 0 {
            return Err(Error::GrainUnavailable);
        }
        Ok(())
    }

    pub async fn keep_recipient_session(
        &self,
        token: &str,
        id: &str,
        grain: &str,
    ) -> Result<Option<String>, Error> {
        let account = self.authorize(token).await?;
        let mut snapshot = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("grain_sessions.snapshot"))?;
        self.require_account_grain_access(&mut snapshot, grain, &account.account_id)
            .await?;
        self.recipient_grain_entry(&mut snapshot, grain, &account.account_id)
            .await?;
        let storage_owner = if self.referrals_enabled
            || truth(
                self.policy_setting(&mut snapshot, "quotaEnabled")
                    .await?
                    .as_ref(),
            ) {
            self.db
                .collection::<Document>("grains")
                .find_one(doc! {"_id":grain})
                .projection(doc! {"userId":1})
                .session(&mut snapshot)
                .await
                .map_err(storage_error("grain_sessions.storage_owner"))?
                .and_then(|g| g.get_str("userId").ok().map(str::to_owned))
        } else {
            None
        };
        let now = DateTime::now();
        let millis = now.timestamp_millis();
        let expires = (millis + 45000).min(account.expires);
        let renewed = self.db.collection::<Document>("sessions")
            .update_one(doc! {"_id":id,"grainId":grain,"userId":&account.account_id,"rustRecipientLogin":hash(token),
                "denied":{"$exists":false},"rustShellLeaseExpires":{"$gt":millis}},
                doc! {"$max":{"timestamp":millis},"$set":{"rustShellLeaseExpires":expires,"rustNativeExpiresAt":DateTime::from_millis(expires)}})
            .await.map_err(storage_error("grain_sessions.renew_recipient"))?;
        if renewed.matched_count != 1 {
            return Err(Error::GrainUnavailable);
        }
        self.record_session_activity(grain, Some(&account.account_id), now)
            .await;
        Ok(storage_owner)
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
        let mut changes = self.grain_session_changes.subscribe();
        loop {
            if !changes.borrow_and_update().ready {
                return Err(Error::Unavailable);
            }
            let row = self
                .db
                .collection::<Document>("sessions")
                .find_one(query.clone())
                .projection(doc! {"denied":1,"hasLoaded":1,"rustShellLeaseExpires":1})
                .await
                .map_err(storage_error("grain_sessions.response"))?
                .ok_or(Error::GrainUnavailable)?;
            let until = super::presentation::millis(row.get("rustShellLeaseExpires"))
                .ok_or(Error::GrainUnavailable)?;
            let remaining = until.saturating_sub(DateTime::now().timestamp_millis());
            if remaining <= 0 {
                return Err(Error::GrainUnavailable);
            }
            if truth(row.get("hasLoaded")) || truth(row.get("denied")) {
                return Ok(());
            }
            tokio::select! {
                changed = changes.changed() => changed.map_err(|_| Error::Unavailable)?,
                _ = tokio::time::sleep(std::time::Duration::from_millis(remaining as u64)) => {},
            }
        }
    }

    pub async fn discard_shared_session(&self, id: &str, webkey_hash: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .delete_one(doc! {"_id":id,"rustShellSession":true,"hashedToken":webkey_hash})
            .await
            .map_err(storage_error("grain_sessions.discard_shared"))?;
        Ok(())
    }

    pub async fn end_previous_native_sessions(&self) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .delete_many(doc! {"rustNativeExpiresAt":{"$exists":true}})
            .await
            .map_err(storage_error("grain_sessions.reset"))?;
        Ok(())
    }

    pub async fn discard_account_session(&self, id: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .delete_one(doc! {"_id":id, "rustShellSession":true,"$or":[{"rustOwnerLogin":{"$exists":true}},{"rustRecipientLogin":{"$exists":true}}]})
            .await
            .map_err(storage_error("grain_sessions.discard"))?;
        Ok(())
    }
}

#[derive(serde::Deserialize)]
pub struct Command {
    #[serde(default, alias = "args")]
    pub argv: Vec<String>,
    #[serde(rename = "deprecatedExecutablePath", alias = "executablePath", default)]
    pub executable: String,
    #[serde(default)]
    pub environ: Vec<Environment>,
}
#[derive(serde::Deserialize)]
pub struct Environment {
    pub key: String,
    pub value: String,
}
pub struct OwnerLaunch {
    pub grain: String,
    pub owner: String,
    pub package: String,
    pub dev: bool,
    pub mount_proc: bool,
    pub command: Command,
    pub identity: Vec<u8>,
    pub tab: Vec<u8>,
    pub profile: crate::read_model::Profile,
    pub parent: String,
    pub expires: i64,
}
fn unhex(value: &str, bytes: usize) -> Result<Vec<u8>, Error> {
    if value.len() != bytes * 2 || !value.is_ascii() {
        return Err(Error::GrainUnavailable);
    }
    (0..bytes)
        .map(|i| {
            u8::from_str_radix(&value[2 * i..2 * i + 2], 16).map_err(|_| Error::GrainUnavailable)
        })
        .collect()
}
impl Repository {
    pub(super) async fn owner_authority(
        &self,
        id: &str,
    ) -> Result<(Document, super::sessions::Account, Document, i64), Error> {
        let now = DateTime::now().timestamp_millis();
        let row=self.find("sessions",doc! {"_id":id,"rustShellSession":true,"rustShellLeaseExpires":{"$gt":now},"hashedToken":{"$exists":false},"denied":{"$exists":false}})
            .await?.ok_or(Error::GrainUnavailable)?;
        let owner = row.get_str("userId").map_err(|_| Error::GrainUnavailable)?;
        let link=self.find("rustShellLinkedSessions",doc! {"_id":row.get_str("rustOwnerLogin").map_err(|_|Error::Unauthorized)?,"accountId":owner}).await?.ok_or(Error::Unauthorized)?;
        let user = self
            .find("users", doc! {"_id":owner,"suspended":{"$exists":false}})
            .await?
            .ok_or(Error::Unauthorized)?;
        let account = self.account_from_documents(&link, user)?;
        let grain=self.find("grains",doc! {"_id":string(&row,"grainId"),"userId":owner,"identityId":string(&row,"identityId"),"trashed":{"$exists":false},"suspended":{"$exists":false}}).await?.ok_or(Error::GrainUnavailable)?;
        let until = account.expires.min(
            row.get_i64("rustShellLeaseExpires")
                .map_err(|_| Error::GrainUnavailable)?,
        );
        Ok((row, account, grain, until))
    }
    pub async fn owner_launch(&self, id: &str, base: &str) -> Result<OwnerLaunch, Error> {
        let (row, account, grain, expires) = self.owner_authority(id).await?;
        let origin = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard
                .replace('*', &format!("ui-{}", string(&row, "hostId")))
        );
        if base != origin {
            return Err(Error::GrainUnavailable);
        }
        let dev = self
            .find("devPackages", doc! {"appId":string(&grain,"appId")})
            .await?;
        let is_dev = dev.is_some();
        let pkg = match dev {
            Some(pkg) => pkg,
            None => self
                .find(
                    "packages",
                    doc! {"_id":string(&grain,"packageId"),"status":"ready"},
                )
                .await?
                .ok_or(Error::Invalid("Grain package is unavailable."))?,
        };
        let command = pkg
            .get_document("manifest")
            .and_then(|m| m.get_document("continueCommand"))
            .map_err(|_| Error::Invalid("Package has no continue command."))?;
        Ok(OwnerLaunch {
            grain: string(&grain, "_id"),
            owner: account.account_id,
            package: string(&pkg, "_id"),
            dev: is_dev,
            mount_proc: is_dev && truth(pkg.get("mountProc")),
            command: mongodb::bson::deserialize_from_document(command.clone())
                .map_err(|_| Error::Invalid("Invalid continue command."))?,
            identity: unhex(&string(&row, "identityId"), 32)?,
            tab: unhex(&string(&row, "tabId"), 16)?,
            profile: crate::read_model::Profile {
                picture_url: self.canonical_picture(&account.user),
                ..self.profile_projection(&account.user)
            },
            parent: string(&row, "parentOrigin"),
            expires,
        })
    }
    pub async fn owner_revoked(&self, id: &str, mut expires: i64) {
        let mut changes = self.grain_session_changes.subscribe();
        let epoch = changes.borrow().epoch;
        loop {
            let state = *changes.borrow_and_update();
            if !state.ready || state.epoch != epoch {
                return;
            }
            let remaining = expires.saturating_sub(DateTime::now().timestamp_millis());
            if remaining <= 0 {
                return;
            }
            let Ok(Ok((_, _, _, until))) = tokio::time::timeout(
                std::time::Duration::from_millis(remaining as u64),
                self.owner_authority(id),
            )
            .await
            else {
                return;
            };
            expires = until;
            let millis = until - DateTime::now().timestamp_millis();
            if millis <= 0 {
                return;
            }
            tokio::select! {
                _=tokio::time::sleep(std::time::Duration::from_millis(millis as u64))=>return,
                result=changes.changed()=>if result.is_err(){return},
            }
        }
    }
    pub async fn owner_loaded(&self, id: &str) -> Result<(), Error> {
        self.db
            .collection::<Document>("sessions")
            .update_one(doc! {"_id":id}, doc! {"$set":{"hasLoaded":true}})
            .await
            .map_err(storage_error("grain_sessions.loaded"))?;
        Ok(())
    }
    pub async fn owner_view_info(
        &self,
        id: &str,
        grain: &str,
        view: capnp::dynamic_struct::Reader<'_>,
        permissions: u32,
    ) -> Result<(), Error> {
        let info = super::package_manifest::structure(view).map_err(|_| Error::Unavailable)?;
        self.db
            .collection::<Document>("sessions")
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"viewInfo":&info,"permissions":vec![true;permissions as usize]}},
            )
            .await
            .map_err(storage_error("grain_sessions.view_info"))?;
        let mut cached = info;
        cached.remove("appTitle");
        cached.remove("grainIcon");
        self.db
            .collection::<Document>("grains")
            .update_one(doc! {"_id":grain}, doc! {"$set":{"cachedViewInfo":cached}})
            .await
            .map_err(storage_error("grain_sessions.cache_view"))?;
        Ok(())
    }
}
