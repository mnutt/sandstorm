//! The owner's access table follows active sharing edges. This projection does
//! not grant access or authorize edits to a token.
use super::{
    error::storage_error,
    presentation::{at, date, string, truth},
    Error, Repository,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn localized(value: Option<&Bson>, fallback: &str) -> String {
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

fn visible_grants<'a>(rows: &'a [Document], owner: &str, private: bool) -> Vec<&'a Document> {
    let mut by_parent = HashMap::<&str, Vec<usize>>::new();
    let mut by_sharer = HashMap::<&str, Vec<usize>>::new();
    let mut included = HashSet::new();
    for (index, row) in rows.iter().enumerate() {
        let sharer = row.get_str("accountId").unwrap_or("");
        // The legacy public-grain table starts with the owner's active forSharing tokens.
        if sharer == owner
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
    let mut pending = by_sharer.remove(owner).unwrap_or_default();
    while let Some(index) = pending.pop() {
        included.insert(index);
        let row = &rows[index];
        if let Ok(id) = row.get_str("_id") {
            pending.extend(by_parent.remove(id).unwrap_or_default());
        }
        if let Some(recipient) = at(row, "owner.user.accountId").and_then(Bson::as_str) {
            pending.extend(by_sharer.remove(recipient).unwrap_or_default());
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
    async fn lock_sharing_grain(
        &self,
        tx: &mut mongodb::ClientSession,
        login: &str,
        lease: &str,
        owner: &str,
    ) -> Result<Document, Error> {
        // Touch both authority documents so a concurrent close, transfer, or
        // suspension conflicts with publishing the grant in this transaction.
        let now = mongodb::bson::DateTime::now();
        let guard = doc! {"$inc": {"rustSharingRevision": 1}};
        let session = self
            .db
            .collection::<Document>("sessions")
            .find_one_and_update(
                doc! {
                    "_id":lease, "rustOwnerLogin":super::hash(login), "userId":owner,
                    "rustShellSession":true, "rustShellLeaseExpires":{"$gt":now.timestamp_millis()},
                    "hashedToken":{"$exists":false}, "denied":{"$exists":false}
                },
                guard.clone(),
            )
            .projection(doc! {"grainId":1, "identityId":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sharing.lease"))?
            .ok_or(Error::GrainUnavailable)?;
        let grain_id = session
            .get_str("grainId")
            .map_err(|_| Error::GrainUnavailable)?;
        let identity = session
            .get_str("identityId")
            .map_err(|_| Error::GrainUnavailable)?;
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one_and_update(
                doc! {
                    "_id":grain_id, "userId":owner, "identityId":identity,
                    "suspended":{"$exists":false}, "trashed":{"$exists":false}
                },
                guard,
            )
            .projection(doc! {"cachedViewInfo.roles":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("sharing.owner"))?
            .ok_or(Error::GrainUnavailable)?;
        Ok(grain)
    }

    pub async fn update_owner_share(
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
                "accountId":&account.account_id, "revoked":{"$ne":true}, "suspended":{"$ne":true}};
            tokens.find_one(filter.clone()).session(&mut *tx)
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
                GrantChange::Revoke => doc! {"revoked":true},
            };
            tokens.update_one(filter, doc! {"$set":fields}).session(&mut *tx)
                .await.map_err(storage_error("sharing.update"))?;
            Ok(())
        }.await;
        write.finish(outcome).await
    }

    pub async fn create_owner_share(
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

    pub async fn owner_sharing_state(&self, lease: &str) -> Result<Value, Error> {
        let (_, account, grain, _) = self.owner_authority(lease).await?;
        let owner = &account.account_id;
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
        let rows:Vec<Document> = self.db.collection("apiTokens")
            .find(doc!{"grainId":string(&grain,"_id"),"revoked":{"$ne":true},"suspended":{"$ne":true}})
            .projection(doc!{"accountId":1,"parentToken":1,"objectId":1,"owner.webkey":1,"owner.user.accountId":1,
                "owner.grain.grainId":1,"forSharing":1,"petname":1,"roleAssignment":1,"created":1})
            .sort(doc!{"created":-1,"_id":1}).await.map_err(storage_error("sharing.tokens"))?
            .try_collect().await.map_err(storage_error("sharing.tokens"))?;
        let rows = visible_grants(&rows, owner, private);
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
                .await
                .map_err(storage_error("sharing.recipients"))?;
            while let Some(user) = cursor
                .try_next()
                .await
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
                "editable": editable(row, owner),
                "kind":if link {"link"} else if recipient.is_some() {"person"} else {"grain"},
                "recipient": if recipient.is_some() {localized(user.and_then(|u|at(u,"profile.name")),"Unknown user")}
                    else if truth(at(row,"owner.grain")) {"Connected grain".into()} else {"Anyone with the link".into()},
                "recipientPictureUrl":user.map(|u| self.picture(u)).unwrap_or_default()})
        }).collect();
        self.owner_authority(lease).await?;
        Ok(
            json!({"owner":true,"private":private,"roles":roles,"grants":grants,
            "defaultRole":default.map_or_else(||"none".into(),|n|n.to_string())}),
        )
    }
}
