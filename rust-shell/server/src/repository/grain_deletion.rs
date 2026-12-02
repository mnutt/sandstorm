//! Logical removal is atomic; filesystem cleanup survives process/transport loss.
use super::error::storage_error;
use super::token_hash;
use super::{
    grain_management::validate_id,
    presentation::{at, string, truth},
    Error, Repository,
};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    ClientSession,
};

use super::records::GrainDeletionRecord;
use crate::domain::PendingGrainDeletion;

impl Repository {
    pub(super) async fn remove_tokens(
        &self,
        query: Document,
        tx: &mut ClientSession,
    ) -> Result<(), Error> {
        let tokens = self.db.collection::<Document>("apiTokens");
        let records = tokens
            .find(doc! {"$and":[&query, {"hasApiHost":{"$exists":true}}]})
            .projection(doc! {"_id":1,"hasApiHost":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_deletion.remove_tokens"))?
            .stream(&mut *tx)
            .try_collect::<Vec<_>>()
            .await
            .map_err(storage_error("grain_deletion.remove_tokens"))?;
        let hosts: Vec<_> = records
            .into_iter()
            .filter(|t| truth(t.get("hasApiHost")))
            .map(|t| token_hash(&string(&t, "_id")))
            .collect();
        if !hosts.is_empty() {
            self.db
                .collection::<Document>("apiHosts")
                .delete_many(doc! {"hash2":{"$in":hosts}})
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_deletion.remove_tokens"))?;
        }
        tokens
            .delete_many(query)
            .session(tx)
            .await
            .map_err(storage_error("grain_deletion.remove_tokens"))?;
        Ok(())
    }

    pub(super) async fn remove_held_tokens(
        &self,
        query: Document,
        tx: &mut ClientSession,
    ) -> Result<(), Error> {
        let mut handles = query.clone();
        handles.insert("frontendRef.notificationHandle", doc! {"$type":"string"});
        handles.insert("owner.clientPowerboxRequest", doc! {"$exists":false});
        let tokens = self.db.collection::<Document>("apiTokens");
        loop {
            let rows: Vec<Document> = tokens
                .find(handles.clone())
                .projection(doc! {"frontendRef.notificationHandle":1})
                .limit(128)
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_deletion.held_handles"))?
                .stream(&mut *tx)
                .try_collect()
                .await
                .map_err(storage_error("grain_deletion.held_handles"))?;
            if rows.is_empty() {
                break;
            }
            let mut ids = Vec::new();
            let mut notices = std::collections::BTreeSet::new();
            for row in &rows {
                ids.push(row.get_str("_id").map_err(|_| Error::GrainUnavailable)?);
                notices.insert(
                    at(row, "frontendRef.notificationHandle")
                        .and_then(Bson::as_str)
                        .ok_or(Error::GrainUnavailable)?,
                );
            }
            self.remove_tokens(doc! {"_id":{"$in":ids}}, tx).await?;
            for key in notices {
                if let Some(wake) = self.release_notification_handle(tx, key, None).await? {
                    self.queue_wake_release(tx, &wake).await?;
                }
            }
        }
        self.remove_tokens(query, tx).await?;
        Ok(())
    }

    pub(super) async fn scheduled_callback_ids(
        &self,
        grain: &str,
        tx: &mut ClientSession,
    ) -> Result<Vec<String>, Error> {
        let mut jobs = self
            .db
            .collection::<Document>("scheduledJobs")
            .find(doc! {"grainId":grain,"callback":{"$type":"string"}})
            .projection(doc! {"_id":0,"callback":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_deletion.callbacks"))?;
        let mut callbacks = Vec::new();
        while let Some(job) = jobs
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("grain_deletion.callbacks"))?
        {
            callbacks.push(token_hash(
                job.get_str("callback")
                    .map_err(|_| Error::GrainUnavailable)?,
            ));
        }
        Ok(callbacks)
    }

    // The caller removed the grain in this transaction, fencing restore and ownership
    // changes. Filesystem removal is acknowledged independently by the durable worker.
    pub(super) async fn queue_deleted_grain(
        &self,
        tx: &mut ClientSession,
        id: &str,
        owner: &str,
        grain: &Document,
        experiments: Option<&Bson>,
    ) -> Result<PendingGrainDeletion, Error> {
        let mine = doc! {"grainId":id,"owner.user.accountId":owner,"trashed":{"$exists":true}};
        self.retire_producer_wakes(tx, id).await?;
        let callbacks = self.scheduled_callback_ids(id, tx).await?;
        self.remove_held_tokens(
            doc! {"$or":[
                {"grainId":id,"owner":{"$exists":false}},
                {"grainId":id,"owner":{"webkey":Bson::Null}},
                {"owner.grain.grainId":id}, mine,
                {"_id":{"$in":callbacks}},
            ]},
            &mut *tx,
        )
        .await?;
        self.delete_views(tx, doc! {"grainId":id}).await?;
        for collection in ["activitySubscriptions", "scheduledJobs"] {
            self.db
                .collection::<Document>(collection)
                .delete_many(doc! {"grainId":id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_deletion.remove_grain"))?;
        }
        if truth(grain.get("lastUsed")) {
            let mut stats = doc! {"_id":ObjectId::new().to_hex(),"type":"grain",
            "lastActive":grain.get("lastUsed").cloned().unwrap_or(Bson::Null),"appId":string(grain,"appId")};
            if let Some(experiments) = experiments {
                stats.insert("experiments", experiments.clone());
            }
            self.db
                .collection::<Document>("deleteStats")
                .insert_one(stats)
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_deletion.remove_grain"))?;
        }
        self.db
            .collection::<Document>("packages")
            .update_many(
                doc! {"appId":string(grain,"appId"),"status":"ready"},
                doc! {"$set":{"shouldCleanup":true}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_deletion.remove_grain"))?;
        self.account_grain_size(tx, owner, grain.get("size"), &Bson::Int32(0))
            .await?;
        self.db
            .collection::<GrainDeletionRecord>("rustShellPendingGrainDeletes")
            .insert_one(GrainDeletionRecord {
                id: id.into(),
                owner_id: owner.to_owned(),
                created: DateTime::now(),
            })
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_deletion.remove_grain"))?;

        Ok(PendingGrainDeletion {
            grain_id: id.into(),
            owner_id: owner.into(),
        })
    }

    pub async fn remove_grain(
        &self,
        token: &str,
        id: &str,
    ) -> Result<Option<PendingGrainDeletion>, Error> {
        validate_id(id)?;
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let grains = self.db.collection::<Document>("grains");
            let grain = grains.find_one(doc! {"_id":id,"userId":&account.account_id})
                .projection(doc! {"trashed":1,"lastUsed":1,"appId":1,"size":1})
                .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
            let mine = doc! {"grainId":id,"owner.user.accountId":&account.account_id,"trashed":{"$exists":true}};
            if let Some(grain) = grain {
                if !truth(grain.get("trashed")) { return Err(Error::GrainNotTrashed); }
                // Removing the document also serializes against concurrent restore/transfer.
                grains.delete_one(doc! {"_id":id,"userId":&account.account_id})
                    .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                self.queue_deleted_grain(tx, id, &account.account_id, &grain, account.user.get("experiments")).await.map(Some)
            } else {
                let tokens = self.db.collection::<Document>("apiTokens");
                let item = tokens.find_one(doc! {"grainId":id,"owner.user.accountId":&account.account_id,"objectId":{"$exists":false}})
                    .sort(doc! {"trashed":1}).session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?
                    .ok_or(Error::GrainUnavailable)?;
                if !truth(item.get("trashed")) { return Err(Error::GrainNotTrashed); }
                let records = tokens.find(mine.clone()).session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?
                    .stream(&mut *tx).try_collect::<Vec<_>>().await.map_err(storage_error("grain_deletion.remove_grain"))?;
                // Preserve each distinct identity once, using the current account
                // profile just as the legacy removeApiTokens(saveOldUsers) path does.
                let mut identities = std::collections::BTreeSet::new();
                let credentials = at(&account.user,"loginCredentials").and_then(Bson::as_array)
                    .into_iter().flatten().filter_map(Bson::as_document)
                    .map(|c| string(c,"id")).collect::<Vec<_>>();
                let mut profile = doc! {"displayName":{"defaultText":string(&account.user,"profile.name")}};
                for (source,dest) in [("handle","preferredHandle"),("pronoun","pronouns")] {
                    if let Some(value) = at(&account.user,&format!("profile.{source}")) { profile.insert(dest,value.clone()); }
                }
                let old_users: Vec<_> = records.iter().filter_map(|record| {
                    let identity = string(record,"owner.user.identityId");
                    if identity.is_empty() || !identities.insert(identity.clone()) { return None; }
                    Some(doc! {"identityId":identity,"credentialIds":&credentials,"profile":&profile})
                }).collect();
                if !old_users.is_empty() {
                    grains.update_one(doc! {"_id":id},doc! {"$push":{"oldUsers":{"$each":old_users}}})
                        .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                }
                self.remove_held_tokens(mine,&mut *tx).await?;
                self.db.collection::<Document>("sessions").delete_many(doc! {"grainId":id,"userId":&account.account_id,"rustShellSession":true})
                    .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;

                Ok(None)
            }
        }.await;
        write.finish(outcome).await
    }

    pub async fn pending_grain_deletes(&self) -> Result<Vec<PendingGrainDeletion>, Error> {
        let records = self
            .db
            .collection::<GrainDeletionRecord>("rustShellPendingGrainDeletes")
            .find(doc! {"creating":{"$ne":true}})
            .await
            .map_err(storage_error("grain_deletion.pending_grain_deletes"))?
            .try_collect::<Vec<_>>()
            .await
            .map_err(storage_error("grain_deletion.pending_grain_deletes"))?;
        Ok(records
            .into_iter()
            .map(|d| PendingGrainDeletion {
                grain_id: d.id,
                owner_id: d.owner_id,
            })
            .collect())
    }

    pub async fn finish_grain_delete(&self, job: &PendingGrainDeletion) -> Result<(), Error> {
        self.db
            .collection::<GrainDeletionRecord>("rustShellPendingGrainDeletes")
            .delete_one(doc! {"_id":&job.grain_id,"ownerId":&job.owner_id,"creating":{"$ne":true}})
            .await
            .map_err(storage_error("grain_deletion.finish_grain_delete"))?;
        Ok(())
    }
}
