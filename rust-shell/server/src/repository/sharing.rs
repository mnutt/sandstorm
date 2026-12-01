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
    if truth(role.get("addPermissions")) || truth(role.get("removePermissions")) {
        return "custom".into();
    }
    if role.contains_key("none") {
        return "none".into();
    }
    if role.contains_key("allAccess") {
        return "all".into();
    }
    let id = match role.get("roleId") {
        Some(Bson::Int32(n)) => u32::try_from(*n).ok(),
        Some(Bson::Int64(n)) => u32::try_from(*n).ok(),
        Some(Bson::Double(n)) if *n >= 0. && *n <= u32::MAX as f64 && n.fract() == 0. => {
            Some(*n as u32)
        }
        _ => None,
    };
    id.map_or_else(|| "custom".into(), |n| n.to_string())
}

fn sharing_link(row: &Document) -> bool {
    truth(row.get("forSharing")) && (!truth(row.get("owner")) || at(row, "owner.webkey").is_some())
}

fn visible_grants<'a>(
    rows: &'a [Document],
    account: &str,
    grain_owner: &str,
    private: bool,
) -> Vec<&'a Document> {
    let mut by_parent = HashMap::<&str, Vec<usize>>::new();
    let mut by_sharer = HashMap::<&str, Vec<usize>>::new();
    let mut included = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let sharer = row.get_str("accountId").unwrap_or("");
        // The legacy public-grain table starts with the account's active forSharing tokens.
        if sharer == account
            && row.get_bool("forSharing").unwrap_or(false)
            && matches!(at(row, "owner.webkey"), None | Some(Bson::Null))
        {
            included.insert(index);
        }
        if private {
            if let Some(parent) = row.get_str("parentToken").ok().filter(|s| !s.is_empty()) {
                by_parent.entry(parent).or_default().push(index);
            } else {
                by_sharer.entry(sharer).or_default().push(index);
            }
        }
    }
    let mut pending = by_sharer.remove(account).unwrap_or_default();
    while let Some(index) = pending.pop() {
        included.insert(index);
        let row = &rows[index];
        if let Ok(id) = row.get_str("_id") {
            pending.extend(by_parent.remove(id).unwrap_or_default());
        }
        if let Some(recipient) = at(row, "owner.user.accountId").and_then(Bson::as_str) {
            if recipient != grain_owner {
                pending.extend(by_sharer.remove(recipient).unwrap_or_default());
            }
        }
    }
    rows.iter()
        .enumerate()
        .filter_map(|(i, row)| {
            (included.contains(&i)
                && !truth(row.get("objectId"))
                && (sharing_link(row)
                    || truth(at(row, "owner.user"))
                    || truth(at(row, "owner.grain"))))
            .then_some(row)
        })
        .collect()
}

pub enum GrantChange<'a> {
    Edit {
        label: &'a str,
        role: Option<&'a str>,
    },
    Revoke,
}

fn editable(row: &Document, owner: &str) -> bool {
    row.get_str("accountId").ok() == Some(owner)
        && !truth(row.get("parentToken"))
        && !truth(row.get("objectId"))
        && (sharing_link(row) || truth(at(row, "owner.user")))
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
                .filter(|&id| roles.is_some_and(|list| (id as usize) < list.len()))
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
            .projection(doc! {"cachedViewInfo.roles":1,"cachedViewInfo.permissions":1,"userId":1,"private":1})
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
        let (grain, _) = Box::pin(self.sharing_context(tx, login, lease, account, doc! {})).await?;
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
        Ok(grain)
    }

    pub async fn update_share(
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
                .filter(|r| editable(r, &account.account_id)).ok_or(Error::GrantNotEditable)?;
            let fields = match change {
                GrantChange::Edit {label, role} => {
                    let mut fields = doc! {"petname":label.trim()};
                    if let Some(role) = role {
                        fields.insert("roleAssignment", role_assignment(&grain, role)?);
                    }
                    fields
                }
                GrantChange::Revoke => {
                    if truth(token.get("hasApiHost")) {
                        self.db.collection::<Document>("apiHosts")
                            .update_one(doc! {"hash2":super::token_hash(id)}, doc! {"$set":{"revoked":true}})
                            .session(&mut *tx).await.map_err(storage_error("sharing.revoke_discovery"))?;
                    }
                    doc! {"revoked":true}
                }
            };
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
        let default = roles
            .iter()
            .position(|r| r.as_document().is_some_and(|r| truth(r.get("default"))));
        let roles:Vec<_> = roles.iter().enumerate().map(|(i,r)| {
            let role = r.as_document();
            json!({"key":i.to_string(), "title":localized(role.and_then(|r| r.get("title")), &format!("Role {}",i+1)),
                "description":localized(role.and_then(|r| r.get("description")), "")})
        }).collect();
        let mut cursor = self.db.collection("apiTokens")
            .find(doc!{"grainId":string(&grain,"_id"),"revoked":{"$ne":true},"suspended":{"$ne":true},"trashed":{"$exists":false},
                "objectId":{"$exists":false},"frontendRef":{"$exists":false}})
            .projection(doc!{"accountId":1,"parentToken":1,"owner.webkey":1,"owner.user.accountId":1,
                "owner.grain.grainId":1,"forSharing":1,"petname":1,"roleAssignment":1,"created":1})
            .sort(doc!{"created":-1,"_id":1}).session(&mut tx).await.map_err(storage_error("sharing.tokens"))?;
        let mut rows = Vec::new();
        while let Some(row) = cursor
            .next(&mut tx)
            .await
            .transpose()
            .map_err(storage_error("sharing.tokens"))?
        {
            rows.push(row);
        }
        let rows = visible_grants(&rows, actor, owner, private);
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
        let grants:Vec<_> = rows.into_iter().map(|row| {
            let recipient = at(row,"owner.user.accountId").and_then(Bson::as_str);
            let user = recipient.and_then(|id| users.get(id));
            let link = sharing_link(row);
            let inherited = truth(row.get("parentToken"));
            json!({"id":string(row,"_id"),"label":localized(row.get("petname"),"Unlabeled link"),
                "role":role_key(row),"created":date(row.get("created")),"inherited":inherited,
                "editable": editable(row, actor),
                "kind":if link {"link"} else if recipient.is_some() {"person"} else {"grain"},
                "recipient": if recipient.is_some() {localized(user.and_then(|u|at(u,"profile.name")),"Unknown user")}
                    else if truth(at(row,"owner.grain")) {"Connected grain".into()} else {"Anyone with the link".into()},
                "recipientPictureUrl":user.map(|u| self.picture(u)).unwrap_or_default()})
        }).collect();

        self.sharing_snapshot(login, lease).await?;
        Ok(
            json!({"owner":actor == owner,"private":private,"roles":roles,"grants":grants,
            "defaultRole":default.map_or_else(||"none".into(),|n|n.to_string())}),
        )
    }
}
