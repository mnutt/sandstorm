//! Forget only selected recipient tokens, preserving identities used by grain backups.
use super::*;
use crate::repository::account_settings::credential_ids;
use std::collections::BTreeSet;

impl Repository {
    pub(in crate::repository) async fn forget_recipient_tokens(
        &self,
        tx: &mut ClientSession,
        grain: &str,
        account: &str,
        mut eligible: Document,
    ) -> Result<bool, Error> {
        eligible.insert("grainId", grain);
        eligible.insert("owner.user.accountId", account);
        let tokens = self.db.collection::<Document>("apiTokens");
        let grains = self.db.collection::<Document>("grains");
        let err = |e| storage_error("grain_deletion.forget_recipient")(e);
        let user = self.db.collection::<Document>("users").find_one(doc! {"_id":account})
            .projection(doc! {"profile.name":1,"profile.handle":1,"profile.pronoun":1,"loginCredentials.id":1})
            .session(&mut *tx).await.map_err(err)?;
        let archive = user.map(|user| {
            let mut profile = doc! {"displayName":{"defaultText":string(&user,"profile.name")}};
            for (source, dest) in [
                ("profile.handle", "preferredHandle"),
                ("profile.pronoun", "pronouns"),
            ] {
                if let Some(value) = at(&user, source) {
                    profile.insert(dest, value.clone());
                }
            }
            (credential_ids(&user, "loginCredentials"), profile)
        });
        let mut removed = false;
        loop {
            let batch: Vec<Document> = tokens
                .find(eligible.clone())
                .projection(doc! {"owner.user.identityId":1})
                .limit(128)
                .session(&mut *tx)
                .await
                .map_err(err)?
                .stream(&mut *tx)
                .try_collect()
                .await
                .map_err(err)?;
            if batch.is_empty() {
                break;
            }
            if let Some((credentials, profile)) = &archive {
                let identities: BTreeSet<&str> = batch
                    .iter()
                    .filter_map(|row| {
                        at(row, "owner.user.identityId")?
                            .as_str()
                            .filter(|id| !id.is_empty())
                    })
                    .collect();
                for identity in identities {
                    let updated = grains
                        .update_one(
                            doc! {"_id":grain,"oldUsers.identityId":identity},
                            doc! {"$addToSet":{"oldUsers.$.credentialIds":{"$each":credentials}},
                            "$set":{"oldUsers.$.profile":profile}},
                        )
                        .session(&mut *tx)
                        .await
                        .map_err(err)?;
                    if updated.matched_count != 0 {
                        continue;
                    }
                    let record =
                        doc! {"identityId":identity,"credentialIds":credentials,"profile":profile};
                    grains
                        .update_one(
                            doc! {"_id":grain,"oldUsers.identityId":{"$ne":identity}},
                            doc! {"$push":{"oldUsers":record}},
                        )
                        .session(&mut *tx)
                        .await
                        .map_err(err)?;
                }
            }
            let ids = batch
                .into_iter()
                .map(|mut row| row.remove("_id").ok_or(Error::GrainUnavailable))
                .collect::<Result<Vec<_>, _>>()?;
            self.remove_held_tokens(doc! {"_id":{"$in":ids}}, tx)
                .await?;
            removed = true;
        }
        if removed {
            let active = tokens
                .find_one(doc! {"grainId":grain,"owner.user.accountId":account,
                "objectId":{"$exists":false},"trashed":{"$exists":false},"revoked":{"$ne":true},
                "suspended":{"$exists":false}})
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await
                .map_err(err)?;
            if active.is_none() {
                self.delete_views(
                    tx,
                    doc! {"grainId":grain,"userId":account,"rustShellSession":true,
                    "hashedToken":{"$exists":false},"rustOwnerLogin":{"$exists":false}},
                )
                .await?;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "owns an isolated Mongo replica set"]
    async fn expired_recipient_pages_preserve_history_and_independent_views() {
        let (_dir, _mongo, repo) = crate::repository::test_replica::fixture().await;
        let grains = repo.db.collection::<Document>("grains");
        let users = repo.db.collection::<Document>("users");
        let tokens = repo.db.collection::<Document>("apiTokens");
        let sessions = repo.db.collection::<Document>("sessions");
        grains.insert_one(doc! {"_id":"grain","userId":"owner","oldUsers":[{
            "identityId":"same","credentialIds":["old"],"profile":{"displayName":{"defaultText":"Former name"}}
        }]}).await.unwrap();
        users.insert_one(doc! {"_id":"reader","loginCredentials":[{"id":"new"}],"profile":{"name":"New name"}}).await.unwrap();
        let make_token = |id: &str, user: &str| {
            doc! {"_id":id,"grainId":"grain","trashed":1,
            "owner":{"user":{"accountId":user,"identityId":"same"}}}
        };
        tokens
            .insert_many([
                make_token("first", "reader"),
                make_token("second", "reader"),
                make_token("other", "missing-account"),
            ])
            .await
            .unwrap();
        sessions.insert_many([
            doc! {"_id":"bound","grainId":"grain","userId":"reader","rustShellSession":true,"rustRecipientLogin":"login"},
            doc! {"_id":"bearer","grainId":"grain","userId":"reader","rustShellSession":true,"hashedToken":"link"},
        ]).await.unwrap();
        tokens
            .update_one(doc! {"_id":"second"}, doc! {"$unset":{"trashed":1}})
            .await
            .unwrap();

        for (id, user) in [
            ("first", "reader"),
            ("other", "missing-account"),
            ("second", "reader"),
        ] {
            if id == "second" {
                assert!(sessions
                    .find_one(doc! {"_id":"bound"})
                    .await
                    .unwrap()
                    .is_some());
                tokens
                    .update_one(doc! {"_id":id}, doc! {"$set":{"trashed":1}})
                    .await
                    .unwrap();
            }
            let mut tx = repo.db.client().start_session().await.unwrap();
            tx.start_transaction().await.unwrap();
            let page = doc! {"_id":{"$in":[id]},"trashed":{"$lt":2}};
            assert!(repo
                .forget_recipient_tokens(&mut tx, "grain", user, page)
                .await
                .unwrap());
            tx.commit_transaction().await.unwrap();
        }
        let grain = grains
            .find_one(doc! {"_id":"grain"})
            .await
            .unwrap()
            .unwrap();
        let history = grain.get_array("oldUsers").unwrap();
        assert_eq!(history.len(), 1);
        let row = history[0].as_document().unwrap();
        assert_eq!(
            row.get_array("credentialIds").unwrap(),
            &vec![Bson::from("old"), Bson::from("new")]
        );
        assert_eq!(string(row, "profile.displayName.defaultText"), "New name");
        assert!(sessions
            .find_one(doc! {"_id":"bound"})
            .await
            .unwrap()
            .is_none());
        assert!(sessions
            .find_one(doc! {"_id":"bearer"})
            .await
            .unwrap()
            .is_some());
        assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 0);
    }
}
