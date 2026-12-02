//! Bound each identity page by examined accounts, including pages with few visible members.
use super::*;
use futures::TryStreamExt;

pub(in crate::repository::powerbox) const IDENTITY_PAGE: usize = 32;

fn credential_fields() -> Document {
    doc! {"services.email.email":1,"services.google.hd":1,"services.ldap.id":1,"services.oidc.id":1,"services.saml.id":1}
}

impl Repository {
    async fn shared_organization(
        &self,
        tx: &mut ClientSession,
        viewer: &Account,
    ) -> Result<Option<Document>, Error> {
        let Some(Bson::Document(membership)) =
            self.policy_setting(tx, "organizationMembership").await?
        else {
            return Ok(None);
        };
        if !membership
            .values()
            .filter_map(Bson::as_document)
            .any(|r| truth(r.get("enabled")))
        {
            return Ok(None);
        }
        let settings = self.policy_setting(tx, "organizationSettings").await?;
        if settings
            .as_ref()
            .and_then(Bson::as_document)
            .and_then(|s| s.get("shareContacts"))
            .is_some_and(|v| v.as_bool() != Some(true))
        {
            return Ok(None);
        }
        let refs =
            super::super::super::account_settings::credential_ids(&viewer.user, "loginCredentials");
        let mut rows = self
            .db
            .collection::<Document>("users")
            .find(doc! {"_id":{"$in":refs}})
            .projection(credential_fields())
            .session(&mut *tx)
            .await
            .map_err(storage_error("powerbox.member"))?;
        while let Some(row) = rows
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("powerbox.member"))?
        {
            if super::super::super::grain_policy::credential_in_organization(&membership, &row) {
                return Ok(Some(membership));
            }
        }
        Ok(None)
    }

    pub(super) async fn contacts_page(
        &self,
        tx: &mut ClientSession,
        viewer: &Account,
        after: Option<&str>,
        target: Option<&str>,
    ) -> Result<(Vec<Document>, Option<String>), Error> {
        let membership = self.shared_organization(tx, viewer).await?;
        let mut bounds = doc! {"$type":"string"};
        if let Some(id) = target {
            bounds.insert("$eq", id);
        }
        if let Some(id) = after {
            bounds.insert("$gt", id);
        }
        let users = self.db.collection::<Document>("users");
        let contacts = self.db.collection::<Document>("contacts");
        let mut accounts = doc! {"loginCredentials":{"$exists":true},"suspended":{"$exists":false}};
        let mut next = None;
        let profile = doc! {"profile":1,"loginCredentials":1,"nonloginCredentials":1};
        if let Some(membership) = membership {
            accounts.insert("_id", bounds);
            // Join only the selected account page. Keep the membership check identical
            // to selection, including legacy email-domain precedence and aliases.
            let pipeline = vec![
                doc! {"$match":accounts},
                doc! {"$sort":{"_id":1}},
                doc! {"$limit":(IDENTITY_PAGE+1) as i64},
                doc! {"$project":profile},
                doc! {"$lookup":{"from":"contacts","localField":"_id","foreignField":"accountId",
                "pipeline":[{"$match":{"ownerId":&viewer.account_id}},{"$limit":1},{"$project":{"_id":1}}],"as":"personal"}},
                doc! {"$lookup":{"from":"users","localField":"loginCredentials.id","foreignField":"_id",
                "pipeline":[{"$match":{"type":"credential"}},{"$project":credential_fields()}],"as":"credentials"}},
            ];
            let mut rows: Vec<Document> = users
                .aggregate(pipeline)
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.people"))?
                .stream(&mut *tx)
                .try_collect()
                .await
                .map_err(storage_error("powerbox.people"))?;
            if rows.len() > IDENTITY_PAGE {
                rows.pop();
                next = rows
                    .last()
                    .and_then(|r| r.get_str("_id").ok())
                    .map(str::to_owned);
            }
            rows.retain_mut(|row| {
                let personal = row
                    .remove("personal")
                    .and_then(|v| v.as_array().map(|a| !a.is_empty()))
                    .unwrap_or(false);
                let credentials = row.remove("credentials");
                personal
                    || credentials
                        .as_ref()
                        .and_then(Bson::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Bson::as_document)
                        .any(|c| {
                            super::super::super::grain_policy::credential_in_organization(
                                &membership,
                                c,
                            )
                        })
            });
            Ok((rows, next))
        } else {
            // A personal address book can contain duplicate edges. Keyset paging
            // by account ID skips duplicates without dropping the next person.
            let edges: Vec<Document> = contacts
                .find(doc! {"ownerId":&viewer.account_id,"accountId":bounds})
                .sort(doc! {"accountId":1})
                .limit((IDENTITY_PAGE + 1) as i64)
                .projection(doc! {"accountId":1,"_id":0})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.contacts"))?
                .stream(&mut *tx)
                .try_collect()
                .await
                .map_err(storage_error("powerbox.contacts"))?;
            let mut ids: Vec<&str> = edges
                .iter()
                .filter_map(|r| r.get_str("accountId").ok())
                .collect();
            if ids.len() > IDENTITY_PAGE {
                ids.pop();
                next = ids.last().map(|s| (*s).to_owned());
            }
            if ids.is_empty() {
                return Ok((vec![], next));
            }
            accounts.insert("_id", doc! {"$in":ids});
            let rows = users
                .find(accounts)
                .projection(profile)
                .sort(doc! {"_id":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("powerbox.people"))?
                .stream(tx)
                .try_collect()
                .await
                .map_err(storage_error("powerbox.people"))?;
            Ok((rows, next))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{account_settings::credential_ids, test_replica::fixture};
    #[tokio::test]
    #[ignore = "owns isolated Mongo replica set"]
    async fn identity_pages_advance_past_nonmembers_and_recheck_selected_person() {
        let (_dir, _mongo, repo) = fixture().await;
        let cookie = repo
            .login_with_dev_account("Alice", true, None)
            .await
            .unwrap()
            .token;
        let viewer = repo.authorize(&cookie).await.unwrap();
        let settings = repo.db.collection::<Document>("settings");
        settings
            .update_one(
                doc! {"_id":"organizationMembership"},
                doc! {"$set":{"value":{"ldap":{"enabled":true}}}},
            )
            .upsert(true)
            .await
            .unwrap();
        let users = repo.db.collection::<Document>("users");
        let login = credential_ids(&viewer.user, "loginCredentials");
        users
            .update_one(
                doc! {"_id":&login[0]},
                doc! {"$set":{"services.ldap.id":"member"}},
            )
            .await
            .unwrap();
        for n in 0..35 {
            let id = format!("page-{n:02}");
            let credential = format!("cred-{n:02}");
            users
                .insert_one(doc! {"_id":&id,"loginCredentials":[{"id":&credential}]})
                .await
                .unwrap();
            if n == 34 {
                users.insert_one(doc!{"_id":credential,"type":"credential","services":{"ldap":{"id":"member"}}}).await.unwrap();
            }
        }
        let contacts = repo.db.collection::<Document>("contacts");
        contacts
            .insert_one(doc! {"ownerId":&viewer.account_id,"accountId":"page-02"})
            .await
            .unwrap();
        let mut tx = repo.gateway_snapshot().await.unwrap();
        let (first, cursor) = repo
            .contacts_page(&mut tx, &viewer, Some("page-"), None)
            .await
            .unwrap();
        assert_eq!(cursor.as_deref(), Some("page-31"));
        assert_eq!(
            first
                .iter()
                .map(|r| r.get_str("_id").unwrap())
                .collect::<Vec<_>>(),
            ["page-02"]
        );
        let (rest, _) = repo
            .contacts_page(&mut tx, &viewer, cursor.as_deref(), None)
            .await
            .unwrap();
        assert!(rest
            .iter()
            .any(|r| r.get_str("_id").ok() == Some("page-34")));
        drop(tx);
        users.delete_one(doc! {"_id":"cred-34"}).await.unwrap();
        let mut tx = repo.gateway_snapshot().await.unwrap();
        assert!(repo
            .contacts_page(&mut tx, &viewer, None, Some("page-34"))
            .await
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            repo.contacts_page(&mut tx, &viewer, None, Some("page-02"))
                .await
                .unwrap()
                .0
                .len(),
            1
        );
    }
}
