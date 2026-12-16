//! The access table follows sharing edges downstream of the signed-in account. This projection does
//! not grant access or authorize edits to a token.
use super::{
    error::storage_error,
    presentation::{at, date, string, truth},
    Error, Repository,
};
use mongodb::bson::{doc, Bson, Document};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(super) fn localized(value: Option<&Bson>, fallback: &str) -> String {
    value
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.as_document()?.get_str("defaultText").ok())
        })
        .unwrap_or(fallback)
        .to_owned()
}

fn role_key(row: &Document) -> String {
    let Ok(role) = row.get_document("roleAssignment") else {
        return "none".into();
    };
    if ["addPermissions", "removePermissions"].iter().any(|field| {
        role.get_array(*field)
            .is_ok_and(|bits| bits.iter().any(|b| b.as_bool() == Some(true)))
    }) {
        return "custom".into();
    }
    if role.contains_key("none") {
        return "none".into();
    }
    if role.contains_key("allAccess") {
        return "all".into();
    }
    let id = role.get("roleId").and_then(super::shared_links::role_id);
    id.map_or_else(|| "custom".into(), |n| n.to_string())
}

fn sharing_link(row: &Document) -> bool {
    truth(row.get("forSharing")) && (!truth(row.get("owner")) || at(row, "owner.webkey").is_some())
}

fn owner_grants(rows: Vec<Document>, owner: &str) -> Vec<Document> {
    let mut by_parent = HashMap::<&str, Vec<usize>>::new();
    let mut by_sharer = HashMap::<&str, Vec<usize>>::new();
    let mut included = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let sharer = row.get_str("accountId").unwrap_or("");
        if let Some(parent) = row.get_str("parentToken").ok().filter(|s| !s.is_empty()) {
            by_parent.entry(parent).or_default().push(index);
        } else {
            by_sharer.entry(sharer).or_default().push(index);
        }
    }
    let mut pending = by_sharer.remove(owner).unwrap_or_default();
    while let Some(index) = pending.pop() {
        if !included.insert(index) {
            continue;
        }
        let row = &rows[index];
        if let Ok(id) = row.get_str("_id") {
            pending.extend(by_parent.remove(id).unwrap_or_default());
        }
        if let Some(recipient) = at(row, "owner.user.accountId").and_then(Bson::as_str) {
            if recipient != owner {
                pending.extend(by_sharer.remove(recipient).unwrap_or_default());
            }
        }
    }
    rows.into_iter()
        .enumerate()
        .filter_map(|(i, row)| {
            (included.contains(&i)
                && !truth(row.get("objectId"))
                && (sharing_link(&row)
                    || truth(at(&row, "owner.user"))
                    || truth(at(&row, "owner.grain"))))
            .then_some(row)
        })
        .collect()
}

// Historical parented forSharing links can be issued by the actor even when their
// source lies outside the actor's downstream graph. Display them without exposing
// their source or expanding the actor's downstream traversal from those links.
fn merge_own_links(rows: &mut Vec<Document>, own: Vec<Document>) {
    let visible: HashSet<_> = rows.iter().map(|row| string(row, "_id")).collect();
    rows.extend(
        own.into_iter()
            .filter(|row| !visible.contains(&string(row, "_id"))),
    );
}

fn active_ancestry(
    start: &str,
    parents: &HashMap<String, Option<String>>,
    memo: &mut HashMap<String, bool>,
) -> bool {
    let mut path = HashSet::new();
    let mut id = start;
    let active = loop {
        if let Some(ok) = memo.get(id) {
            break *ok;
        }
        if !path.insert(id.to_owned()) {
            break false;
        }
        match parents.get(id) {
            Some(Some(parent)) => id = parent,
            Some(None) => break true,
            None => break false,
        }
    };
    for key in path {
        memo.insert(key, active);
    }
    active
}

#[derive(Clone, Copy)]
pub enum GrantChange<'a> {
    Edit {
        label: Option<(&'a str, &'a str)>,
        role: Option<(&'a str, &'a str)>,
    },
    Revoke,
}

fn editable(row: &Document, owner: &str) -> bool {
    row.get_str("accountId").ok() == Some(owner)
        && !truth(row.get("parentToken"))
        && !truth(row.get("objectId"))
        && (sharing_link(row) || truth(at(row, "owner.user")))
}

fn revocable(row: &Document, actor: &str) -> bool {
    editable(row, actor)
        || (row.get_str("accountId").ok() == Some(actor)
            && !truth(row.get("parentToken"))
            && at(row, "owner.grain.grainId")
                .and_then(Bson::as_str)
                .is_some())
}

fn role_version(row: &Document) -> Result<String, Error> {
    use sha2::{Digest, Sha256};
    let value = doc! {"role":row.get("roleAssignment").unwrap_or(&Bson::Null)};
    let bytes = value
        .to_vec()
        .map_err(|_| Error::Invalid("Invalid stored sharing role."))?;
    Ok(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        Sha256::digest(bytes),
    ))
}

fn role_assignment(grain: &Document, role: &str) -> Result<Document, Error> {
    Ok(match role {
        "all" => doc! {"allAccess":Bson::Null},
        "none" => doc! {"none":Bson::Null},
        _ => {
            let roles = at(grain, "cachedViewInfo.roles").and_then(Bson::as_array);
            let index = role
                .parse::<u32>()
                .ok()
                .filter(|&id| {
                    roles
                        .and_then(|list| list.get(id as usize))
                        .and_then(Bson::as_document)
                        .is_some_and(|role| !truth(role.get("obsolete")))
                })
                .ok_or(Error::Invalid("Unknown permission role."))?;
            doc! {"roleId":i64::from(index)}
        }
    })
}

impl Repository {
    pub(super) async fn sharing_context(
        &self,
        tx: &mut mongodb::ClientSession,
        login: &str,
        lease: &str,
        account: &str,
        mut session_fields: Document,
    ) -> Result<(Document, Document), Error> {
        session_fields.extend(doc! {"grainId":1,"identityId":1});
        let owner_session = lease.starts_with("ro-");
        let login_field = if owner_session {
            "rustOwnerLogin"
        } else {
            "rustRecipientLogin"
        };
        let session = self.db.collection::<Document>("sessions").find_one(doc! {
            "_id":lease, (login_field):super::hash(login), "userId":account, "rustShellSession":true,
            "rustShellLeaseExpires":{"$gt":mongodb::bson::DateTime::now().timestamp_millis()},
            "hashedToken":{"$exists":false}, "denied":{"$exists":false}, "rustPowerboxClosing":{"$ne":true},
        }).projection(session_fields).session(&mut *tx)
            .await.map_err(storage_error("sharing.lease"))?.ok_or(Error::GrainUnavailable)?;
        let id = session
            .get_str("grainId")
            .map_err(|_| Error::GrainUnavailable)?;
        let mut selector = doc! {"_id":id, "trashed":{"$exists":false}, "suspended":{"$ne":true}};
        if owner_session {
            selector.insert("userId", account);
            selector.insert(
                "identityId",
                session
                    .get_str("identityId")
                    .map_err(|_| Error::GrainUnavailable)?,
            );
        } else {
            selector.insert("userId", doc! {"$ne":account});
            Box::pin(self.require_account_grain_access(tx, id, account)).await?;
        }
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(selector)
            .projection(doc! {"cachedViewInfo.roles":1,"cachedViewInfo.permissions":1,"userId":1,"private":1,
                "packageId":1,"packageSalt":1,"rustUpgradeGeneration":1,"rustPendingUpgrade":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sharing.grain"))?
            .ok_or(Error::GrainUnavailable)?;
        if !owner_session && !truth(grain.get("private")) {
            self.recipient_grain_entry(tx, id, account).await?;
        }
        Ok((grain, session))
    }

    pub(super) async fn lock_sharing_grain(
        &self,
        tx: &mut mongodb::ClientSession,
        login: &str,
        lease: &str,
        account: &str,
    ) -> Result<Document, Error> {
        let (grain, _) =
            Box::pin(self.lock_sharing_context(tx, login, lease, account, doc! {})).await?;
        Ok(grain)
    }

    pub(super) async fn lock_sharing_context(
        &self,
        tx: &mut mongodb::ClientSession,
        login: &str,
        lease: &str,
        account: &str,
        fields: Document,
    ) -> Result<(Document, Document), Error> {
        let (grain, session) =
            Box::pin(self.sharing_context(tx, login, lease, account, fields)).await?;
        let id = grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
        // Conflicting lease closure, grain transfer, and native sharing writes must serialize.
        for (collection, key) in [("sessions", lease), ("grains", id)] {
            self.db
                .collection::<Document>(collection)
                .update_one(doc! {"_id":key}, doc! {"$inc":{"rustSharingRevision":1}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("sharing.lock"))?;
        }
        Ok((grain, session))
    }

    pub async fn update_share(
        &self,
        login: &str,
        lease: &str,
        id: &str,
        change: GrantChange<'_>,
    ) -> Result<(), Error> {
        super::writes::retry_aborted(|| self.try_update_share(login, lease, id, change)).await
    }

    async fn try_update_share(
        &self,
        login: &str,
        lease: &str,
        id: &str,
        change: GrantChange<'_>,
    ) -> Result<(), Error> {
        let mut write = self.begin_write(login).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let grain = self.lock_sharing_grain(tx, login, lease, &account.account_id).await?;
            let tokens = self.db.collection::<Document>("apiTokens");
            let filter = doc! {"_id":id, "grainId":grain.get_str("_id").map_err(|_|Error::GrainUnavailable)?,
                "accountId":&account.account_id, "revoked":{"$ne":true}, "suspended":{"$ne":true}, "trashed":{"$exists":false},
                "objectId":{"$exists":false},"frontendRef":{"$exists":false}};
            let token = tokens.find_one(filter.clone()).session(&mut *tx)
                .await.map_err(storage_error("sharing.grant"))?
                .ok_or(Error::GrantNotEditable)?;
            let fields = match change {
                GrantChange::Edit {label, role} => {
                    if !editable(&token, &account.account_id) { return Err(Error::GrantNotEditable); }
                    let mut fields = Document::new();
                    if let Some((expected, label)) = label {
                        if expected != localized(token.get("petname"), "Unlabeled link") { return Err(Error::GrantChanged); }
                        fields.insert("petname", label.trim());
                    }
                    if let Some((expected, role)) = role {
                        if expected != role_version(&token)? { return Err(Error::GrantChanged); }
                        fields.insert("roleAssignment", role_assignment(&grain, role)?);
                    }
                    fields
                }
                GrantChange::Revoke => {
                    if !revocable(&token, &account.account_id) { return Err(Error::GrantNotEditable); }
                    if truth(token.get("hasApiHost")) {
                        self.db.collection::<Document>("apiHosts")
                            .update_one(doc! {"hash2":super::token_hash(id)}, doc! {"$set":{"revoked":true}})
                            .session(&mut *tx).await.map_err(storage_error("sharing.revoke_discovery"))?;
                    }
                    doc! {"revoked":true}
                }
            };
            if fields.is_empty() { return Ok(()); }
            tokens.update_one(filter, doc! {"$set":fields}).session(&mut *tx)
                .await.map_err(storage_error("sharing.update"))?;
            Ok(())
        }.await;
        write.finish(outcome).await
    }

    pub async fn create_share(
        &self,
        login: &str,
        lease: &str,
        label: &str,
        role: &str,
    ) -> Result<String, Error> {
        let mut write = self.begin_write(login).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let grain = self.lock_sharing_grain(tx, login, lease, &account.account_id).await?;
            let grain_id = grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
            let now = mongodb::bson::DateTime::now();
            let assignment = role_assignment(&grain, role)?;
            let secret = super::login::secret()?;
            self.db.collection::<Document>("apiTokens").insert_one(doc! {
                "_id":super::token_hash(&secret), "grainId":grain_id, "accountId":&account.account_id,
                "roleAssignment":assignment, "petname":label.trim(), "created":now, "expires":Bson::Null,
                "owner":{"webkey":Bson::Null}, "forSharing":true,
            }).session(&mut *tx).await.map_err(storage_error("sharing.create"))?;
            Ok(secret)
        }.await;
        write.finish(outcome).await
    }

    pub(super) fn active_share_filter(grain: &str, now: mongodb::bson::DateTime) -> Document {
        doc! {"grainId":grain, "revoked":{"$ne":true},"suspended":{"$ne":true},
        "trashed":{"$exists":false},"objectId":{"$exists":false},"frontendRef":{"$exists":false},
        "$and":[{"$or":[{"expires":null},{"expires":{"$gt":now}}]},
                {"$or":[{"expiresIfUnused":null},{"expiresIfUnused":{"$gt":now}}]}]}
    }

    async fn active_share_rows(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        now: mongodb::bson::DateTime,
        mut selector: Document,
    ) -> Result<Vec<Document>, Error> {
        selector.extend(Self::active_share_filter(grain, now));
        let mut cursor = self
            .db
            .collection::<Document>("apiTokens")
            .find(selector)
            .projection(
                doc! {"accountId":1,"parentToken":1,"owner.webkey":1,"owner.user.accountId":1,
                "owner.grain.grainId":1,"forSharing":1,"petname":1,"roleAssignment":1,"created":1},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("sharing.tokens"))?;
        let mut rows = Vec::new();
        while let Some(row) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("sharing.tokens"))?
        {
            rows.push(row);
        }
        Ok(rows)
    }

    async fn own_share_links(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        actor: &str,
        now: mongodb::bson::DateTime,
        parented_only: bool,
    ) -> Result<Vec<Document>, Error> {
        let mut selector = doc! {"accountId":actor,"forSharing":true,"owner.webkey":null};
        if parented_only {
            selector.insert("parentToken", doc! {"$type":"string"});
        }
        let candidates = self.active_share_rows(tx, grain, now, selector).await?;
        // Public-grain tables include the actor's own links. Check their ancestry
        // without traversing other recipients or other issuers' unrelated links.
        let mut parents = HashMap::new();
        let mut missing = Vec::new();
        for row in &candidates {
            let parent = row.get_str("parentToken").ok().map(str::to_owned);
            if let Some(id) = &parent {
                missing.push(id.clone());
            }
            parents.insert(string(row, "_id"), parent);
        }
        let mut queried = HashSet::new();
        while !missing.is_empty() {
            let next: Vec<_> = std::mem::take(&mut missing)
                .into_iter()
                .filter(|id| !parents.contains_key(id) && queried.insert(id.clone()))
                .collect();
            for batch in next.chunks(256) {
                for row in self
                    .active_share_rows(tx, grain, now, doc! {"_id":{"$in":batch.to_vec()}})
                    .await?
                {
                    let parent = row.get_str("parentToken").ok().map(str::to_owned);
                    if let Some(id) = &parent {
                        missing.push(id.clone());
                    }
                    parents.insert(string(&row, "_id"), parent);
                }
            }
        }
        let mut valid = HashMap::new();
        Ok(candidates
            .into_iter()
            .filter(|row| {
                (sharing_link(row) || truth(at(row, "owner.user")) || truth(at(row, "owner.grain")))
                    && active_ancestry(&string(row, "_id"), &parents, &mut valid)
            })
            .collect())
    }

    async fn sharing_rows(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        actor: &str,
        owner: &str,
        private: bool,
    ) -> Result<Vec<Document>, Error> {
        let now = mongodb::bson::DateTime::now();
        let own = self.own_share_links(tx, grain, actor, now, private).await?;
        if !private {
            return Ok(own);
        }
        if actor == owner {
            let all = self.active_share_rows(tx, grain, now, doc! {}).await?;
            let mut rows = owner_grants(all, owner);
            merge_own_links(&mut rows, own);
            return Ok(rows);
        }

        let mut issuers = vec![actor.to_owned()];
        let mut seen_issuers = HashSet::from([actor.to_owned()]);
        let mut parents = Vec::<String>::new();
        let mut rows = Vec::new();
        let mut seen_tokens = HashSet::new();
        while !issuers.is_empty() || !parents.is_empty() {
            let mut level = Vec::new();
            for batch in std::mem::take(&mut issuers).chunks(256) {
                level.extend(
                    self.active_share_rows(
                        tx,
                        grain,
                        now,
                        doc! {"accountId":{"$in":batch.to_vec()},"parentToken":null},
                    )
                    .await?,
                );
            }
            for batch in std::mem::take(&mut parents).chunks(256) {
                level.extend(
                    self.active_share_rows(
                        tx,
                        grain,
                        now,
                        doc! {"parentToken":{"$in":batch.to_vec()}},
                    )
                    .await?,
                );
            }
            for row in level {
                let id = string(&row, "_id");
                if !seen_tokens.insert(id.clone()) {
                    continue;
                }
                parents.push(id);
                if let Some(recipient) = at(&row, "owner.user.accountId").and_then(Bson::as_str) {
                    if recipient != owner && seen_issuers.insert(recipient.to_owned()) {
                        issuers.push(recipient.to_owned());
                    }
                }
                if sharing_link(&row)
                    || truth(at(&row, "owner.user"))
                    || truth(at(&row, "owner.grain"))
                {
                    rows.push(row);
                }
            }
        }
        merge_own_links(&mut rows, own);
        Ok(rows)
    }

    async fn sharing_snapshot(
        &self,
        login: &str,
        lease: &str,
    ) -> Result<(mongodb::ClientSession, String, Document), Error> {
        let account = self.authorize(login).await?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("sharing.snapshot"))?;
        let (grain, _) =
            Box::pin(self.sharing_context(&mut tx, login, lease, &account.account_id, doc! {}))
                .await?;
        Ok((tx, account.account_id, grain))
    }

    pub async fn sharing_state(&self, login: &str, lease: &str) -> Result<Value, Error> {
        let (mut tx, account, grain) = self.sharing_snapshot(login, lease).await?;
        let actor = account.as_str();
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::GrainUnavailable)?;
        let private = truth(grain.get("private"));
        let roles = at(&grain, "cachedViewInfo.roles")
            .and_then(Bson::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let default = roles.iter().position(|r| {
            r.as_document()
                .is_some_and(|r| truth(r.get("default")) && !truth(r.get("obsolete")))
        });
        let roles:Vec<_> = roles.iter().enumerate().map(|(i,r)| {
            let role = r.as_document();
            json!({"key":i.to_string(), "title":localized(role.and_then(|r| r.get("title")), &format!("Role {}",i+1)),
                "obsolete":role.is_some_and(|r| truth(r.get("obsolete"))), "description":localized(role.and_then(|r| r.get("description")), "")})
        }).collect();
        let mut rows = Box::pin(self.sharing_rows(
            &mut tx,
            grain.get_str("_id").map_err(|_| Error::GrainUnavailable)?,
            actor,
            owner,
            private,
        ))
        .await?;
        rows.sort_unstable_by(|a, b| {
            b.get_datetime("created")
                .ok()
                .cmp(&a.get_datetime("created").ok())
                .then_with(|| a.get_str("_id").ok().cmp(&b.get_str("_id").ok()))
        });
        let recipients: HashSet<_> = rows
            .iter()
            .filter_map(|r| at(r, "owner.user.accountId")?.as_str())
            .collect();
        let mut users = HashMap::new();
        if !recipients.is_empty() {
            let mut cursor = self
                .db
                .collection::<Document>("users")
                .find(doc! {"_id":{"$in":recipients.into_iter().collect::<Vec<_>>()}})
                .projection(doc! {"profile.name":1,"profile.picture":1,"profile.identicon":1})
                .session(&mut tx)
                .await
                .map_err(storage_error("sharing.recipients"))?;
            while let Some(user) = cursor
                .next(&mut tx)
                .await
                .transpose()
                .map_err(storage_error("sharing.recipients"))?
            {
                users.insert(string(&user, "_id"), user);
            }
        }
        let grants:Vec<_> = rows.iter().map(|row| {
            let recipient = at(row,"owner.user.accountId").and_then(Bson::as_str);
            let user = recipient.and_then(|id| users.get(id));
            let link = sharing_link(row);
            let inherited = truth(row.get("parentToken"));
            Ok(json!({"id":string(row,"_id"),"label":localized(row.get("petname"),"Unlabeled link"),
                "role":role_key(row),"created":date(row.get("created")),"inherited":inherited,
                "editable": editable(row, actor), "revocable":revocable(row,actor), "roleVersion":role_version(row)?,
                "kind":if link {"link"} else if recipient.is_some() {"person"} else {"grain"},
                "recipient": if recipient.is_some() {localized(user.and_then(|u|at(u,"profile.name")),"Unknown user")}
                    else if truth(at(row,"owner.grain")) {"Connected grain".into()} else {"Anyone with the link".into()},
                "recipientPictureUrl":user.map(|u| self.picture(u)).unwrap_or_default()}))
        }).collect::<Result<_,Error>>()?;

        self.sharing_snapshot(login, lease).await?;
        Ok(
            json!({"owner":actor == owner,"private":private,"roles":roles,"grants":grants,
            "defaultRole":default.map_or_else(||"none".into(),|n|n.to_string())}),
        )
    }
}

#[cfg(test)]
mod tests;
