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

impl Repository {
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
                "editable": row.get_str("accountId").ok()==Some(owner) && !inherited && (link || truth(at(row,"owner.user"))),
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
