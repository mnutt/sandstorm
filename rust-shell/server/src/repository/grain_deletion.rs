//! Logical removal is atomic; filesystem cleanup survives process/transport loss.
use super::error::storage_error;
use super::{
    grain_management::validate_id,
    presentation::{at, string, truth},
    Error, Repository,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    ClientSession,
};
use sha2::{Digest, Sha256};

use super::records::GrainDeletionRecord;
use crate::domain::PendingGrainDeletion;

fn token_hash(value: &str) -> String {
    STANDARD.encode(Sha256::digest(value.as_bytes()))
}

impl Repository {
    async fn remove_tokens(&self, query: Document, tx: &mut ClientSession) -> Result<(), Error> {
        let tokens = self.db.collection::<Document>("apiTokens");
        let records = tokens
            .find(query.clone())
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
                .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
            let mine = doc! {"grainId":id,"owner.user.accountId":&account.account_id,"trashed":{"$exists":true}};
            if let Some(grain) = grain {
                if !truth(grain.get("trashed")) { return Err(Error::GrainNotTrashed); }
                // Removing the document also serializes against concurrent restore/transfer.
                grains.delete_one(doc! {"_id":id,"userId":&account.account_id})
                    .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                let jobs = self.db.collection::<Document>("scheduledJobs");
                let callbacks: Vec<String> = jobs.find(doc! {"grainId":id}).session(&mut *tx)
                    .await.map_err(storage_error("grain_deletion.remove_grain"))?.stream(&mut *tx)
                    .try_collect::<Vec<_>>().await.map_err(storage_error("grain_deletion.remove_grain"))?
                    .iter().map(|job| token_hash(&string(job,"callback"))).collect();
                self.remove_tokens(doc! {"$or":[
                    {"grainId":id,"owner":{"$exists":false}},
                    {"grainId":id,"owner":{"webkey":Bson::Null}},
                    {"owner.grain.grainId":id}, mine,
                    {"_id":{"$in":callbacks}},
                ]}, &mut *tx).await?;
                for collection in ["sessions", "activitySubscriptions", "scheduledJobs"] {
                    self.db.collection::<Document>(collection).delete_many(doc! {"grainId":id})
                        .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                }
                if truth(grain.get("lastUsed")) {
                    let mut stats = doc! {"_id":ObjectId::new().to_hex(),"type":"grain",
                        "lastActive":grain.get("lastUsed").cloned().unwrap_or(Bson::Null),"appId":string(&grain,"appId")};
                    if let Some(experiments) = account.user.get("experiments") { stats.insert("experiments",experiments.clone()); }
                    self.db.collection::<Document>("deleteStats").insert_one(stats)
                        .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                }
                self.db.collection::<Document>("packages")
                    .update_many(doc! {"appId":string(&grain,"appId"),"status":"ready"},doc! {"$set":{"shouldCleanup":true}})
                    .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                let decrement = match grain.get("size") {
                    Some(Bson::Int32(n)) if *n > 0 => Some(Bson::Int32(-n)),
                    Some(Bson::Int64(n)) if *n > 0 => Some(Bson::Int64(-n)),
                    Some(Bson::Double(n)) if n.is_finite() && *n > 0.0 => Some(Bson::Double(-n)),
                    _ => None,
                };
                if let Some(size) = decrement {
                    self.db.collection::<Document>("users").update_one(doc! {"_id":&account.account_id},doc! {"$inc":{"storageUsage":size}})
                        .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;
                }
                self.db.collection::<GrainDeletionRecord>("rustShellPendingGrainDeletes")
                    .insert_one(GrainDeletionRecord {id:id.into(),owner_id:account.account_id.clone(),created:DateTime::now()})
                    .session(&mut *tx).await.map_err(storage_error("grain_deletion.remove_grain"))?;

                Ok(Some(PendingGrainDeletion {grain_id:id.into(),owner_id:account.account_id.clone()}))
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
                self.remove_tokens(mine,&mut *tx).await?;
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
            .find(doc! {})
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
            .delete_one(doc! {"_id":&job.grain_id,"ownerId":&job.owner_id})
            .await
            .map_err(storage_error("grain_deletion.finish_grain_delete"))?;
        Ok(())
    }
}
