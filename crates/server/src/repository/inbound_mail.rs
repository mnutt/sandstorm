//! Inbound spool shared with Meteor. An envelope owns one chunked flat EmailMessage;
//! each recipient has an independent claim. The final acknowledgment frees its bytes.
use super::{storage_error, writes, Error, Repository};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, spec::BinarySubtype, Binary, DateTime, Document},
    options::{IndexOptions, ReadConcern, ReturnDocument, WriteConcern},
    IndexModel,
};
use std::collections::BTreeMap;

pub(crate) const MAX_BYTES: usize = (capnp::message::DEFAULT_READER_OPTIONS
    .traversal_limit_in_words
    .unwrap()
    - 256)
    * 8;
const CHUNK: usize = 1 << 20;
const MESSAGES: &str = "sandstormInboundMail";
const JOBS: &str = "sandstormInboundMailJobs";
const CHUNKS: &str = "sandstormInboundMailChunks";

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Job {
    #[serde(rename = "_id")]
    id: String,
    message_id: String,
    pub public_id: String,
    pub grain_id: String,
    pub owner_id: String,
    lease: String,
    attempt: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mailbox {
    Available,
    Paused,
    Gone,
}

pub(super) fn paused(row: &Document) -> bool {
    row.contains_key("trashed")
        || row.get_bool("suspended").unwrap_or(false)
        || row.contains_key("rustPendingUpgrade")
}

#[derive(serde::Deserialize)]
struct Message {
    size: i64,
    chunks: usize,
    remaining: i64,
}

impl Repository {
    pub(super) async fn ensure_inbound_mail_indexes(&self) -> Result<(), Error> {
        let err = |e| storage_error("inbound_mail.index")(e);
        self.db
            .collection::<Document>(CHUNKS)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"messageId":1,"index":1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await
            .map_err(err)?;
        self.db
            .collection::<Document>(JOBS)
            .create_index(IndexModel::builder().keys(doc! {"nextAttempt":1}).build())
            .await
            .map_err(err)?;
        Ok(())
    }

    pub(crate) async fn enqueue_inbound_mail(
        &self,
        recipients: &BTreeMap<String, (String, String)>,
        encoded: &[u8],
    ) -> Result<(), Error> {
        if encoded.is_empty() || encoded.len() > MAX_BYTES || recipients.is_empty() {
            return Err(Error::Invalid("Invalid inbound envelope."));
        }
        let id = super::new_sturdy_ref()?;
        writes::retry_aborted(|| self.insert_inbound_mail(&id, recipients, encoded)).await
    }

    async fn insert_inbound_mail(
        &self,
        id: &str,
        recipients: &BTreeMap<String, (String, String)>,
        encoded: &[u8],
    ) -> Result<(), Error> {
        let err = |e| storage_error("inbound_mail.enqueue")(e);
        let mut tx = self.db.client().start_session().await.map_err(err)?;
        tx.start_transaction()
            .write_concern(WriteConcern::majority())
            .await
            .map_err(err)?;
        let metadata = doc! {
            "_id": id,
            "format": "capnp-email-v1",
            "size": encoded.len() as i64,
            "chunks": encoded.len().div_ceil(CHUNK) as i32,
            "remaining": recipients.len() as i64,
        };
        self.db
            .collection::<Document>(MESSAGES)
            .insert_one(metadata)
            .session(&mut tx)
            .await
            .map_err(err)?;
        for (index, bytes) in encoded.chunks(CHUNK).enumerate() {
            self.db
                .collection::<Document>(CHUNKS)
                .insert_one(doc! {"messageId":id,"index":index as i32,
                "bytes":Binary {subtype:BinarySubtype::Generic,bytes:bytes.to_vec()}})
                .session(&mut tx)
                .await
                .map_err(err)?;
        }
        let now = DateTime::now();
        let mut recipients = recipients.iter();
        loop {
            let jobs = recipients
                .by_ref()
                .take(128)
                .map(|(public, (grain, owner))| {
                    Ok(doc! {
                        "_id":super::new_sturdy_ref()?,"messageId":id,"publicId":public,
                        "grainId":grain,"ownerId":owner,"nextAttempt":now,"attempt":0
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?;
            if jobs.is_empty() {
                break;
            }
            self.db
                .collection::<Document>(JOBS)
                .insert_many(jobs)
                .session(&mut tx)
                .await
                .map_err(err)?;
        }
        writes::commit_once_more_if_unknown(&mut tx).await
    }

    pub(crate) async fn next_inbound_mail(&self) -> Result<Option<DateTime>, Error> {
        let row = self
            .db
            .collection::<Document>(JOBS)
            .find_one(doc! {"nextAttempt":{"$type":"date"}})
            .sort(doc! {"nextAttempt":1})
            .projection(doc! {"_id":0,"nextAttempt":1})
            .await
            .map_err(storage_error("inbound_mail.next"))?;
        row.map(|r| {
            r.get_datetime("nextAttempt")
                .copied()
                .map_err(|_| Error::Unavailable)
        })
        .transpose()
    }

    pub(crate) async fn inbound_mail_lease_current(&self, job: &Job) -> Result<bool, Error> {
        self.db
            .collection::<Document>(JOBS)
            .find_one(doc! {"_id":&job.id,"lease":&job.lease,"nextAttempt":{"$gt":DateTime::now()}})
            .projection(doc! {"_id":1})
            .await
            .map(|r| r.is_some())
            .map_err(storage_error("inbound_mail.lease"))
    }

    pub(crate) async fn claim_inbound_mail(&self) -> Result<Option<Job>, Error> {
        let now = DateTime::now();
        let claim = doc! {
            "$inc": {"attempt": 1},
            "$set": {
                "lease": super::new_sturdy_ref()?,
                "nextAttempt": DateTime::from_millis(now.timestamp_millis() + 120_000),
            }
        };
        self.db
            .collection::<Job>(JOBS)
            .find_one_and_update(doc! {"nextAttempt":{"$lte":now}}, claim)
            .write_concern(WriteConcern::majority())
            .sort(doc! {"nextAttempt":1})
            .return_document(ReturnDocument::After)
            .await
            .map_err(storage_error("inbound_mail.claim"))
    }

    /// A trashed or suspended grain still owns its pending delivery. Its usual launch
    /// checks defer the attempt. A deleted or reassigned mailbox has no matching owner.
    pub(crate) async fn inbound_mail_target(&self, job: &Job) -> Result<Mailbox, Error> {
        let row = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":&job.grain_id,"publicId":&job.public_id,"userId":&job.owner_id})
            .read_concern(ReadConcern::majority())
            .projection(doc! {"trashed":1,"suspended":1,"rustPendingUpgrade":1})
            .await
            .map_err(storage_error("inbound_mail.target"))?;
        Ok(match row {
            None => Mailbox::Gone,
            Some(row) if paused(&row) => Mailbox::Paused,
            Some(_) => Mailbox::Available,
        })
    }

    pub(crate) async fn inbound_mail_bytes(&self, job: &Job) -> Result<Vec<u8>, Error> {
        let err = |e| storage_error("inbound_mail.payload")(e);
        let meta = self
            .db
            .collection::<Message>(MESSAGES)
            .find_one(doc! {"_id":&job.message_id,"format":"capnp-email-v1"})
            .await
            .map_err(err)?
            .ok_or(Error::Unavailable)?;
        let size = usize::try_from(meta.size).map_err(|_| Error::Unavailable)?;
        if size == 0 || size > MAX_BYTES || meta.chunks != size.div_ceil(CHUNK) {
            return Err(Error::Unavailable);
        }
        let mut bytes = Vec::with_capacity(size);
        let mut cursor = self
            .db
            .collection::<Document>(CHUNKS)
            .find(doc! {"messageId":&job.message_id})
            .sort(doc! {"index":1})
            .batch_size(1)
            .await
            .map_err(err)?;
        for index in 0..meta.chunks {
            let row = cursor
                .try_next()
                .await
                .map_err(err)?
                .ok_or(Error::Unavailable)?;
            let part = row
                .get_binary_generic("bytes")
                .map_err(|_| Error::Unavailable)?;
            if row.get_i32("index").ok() != Some(index as i32)
                || part.len() != CHUNK.min(size - bytes.len())
            {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(part);
        }
        if cursor.try_next().await.map_err(err)?.is_some() {
            return Err(Error::Unavailable);
        }
        Ok(bytes)
    }

    pub(crate) async fn retry_inbound_mail(&self, job: &Job) -> Result<(), Error> {
        let delay = (5000i64 << job.attempt.saturating_sub(1).clamp(0, 10)).min(3_600_000);
        let next = DateTime::from_millis(DateTime::now().timestamp_millis() + delay);
        self.db
            .collection::<Document>(JOBS)
            .update_one(
                doc! {"_id":&job.id,"lease":&job.lease},
                doc! {"$set":{"nextAttempt":next},"$unset":{"lease":1}},
            )
            .await
            .map_err(storage_error("inbound_mail.retry"))?;
        Ok(())
    }

    pub(crate) async fn finish_inbound_mail(&self, job: &Job) -> Result<(), Error> {
        let err = |e| storage_error("inbound_mail.finish")(e);
        writes::retry_aborted(|| async {
            let mut tx = self.db.client().start_session().await.map_err(err)?;
            tx.start_transaction()
                .write_concern(WriteConcern::majority())
                .await
                .map_err(err)?;
            if self
                .db
                .collection::<Document>(JOBS)
                .delete_one(doc! {"_id":&job.id,"lease":&job.lease})
                .session(&mut tx)
                .await
                .map_err(err)?
                .deleted_count
                == 0
            {
                return Ok(());
            }
            let meta = self
                .db
                .collection::<Message>(MESSAGES)
                .find_one_and_update(
                    doc! {"_id":&job.message_id,"remaining":{"$gt":0}},
                    doc! {"$inc":{"remaining":-1}},
                )
                .session(&mut tx)
                .await
                .map_err(err)?
                .ok_or(Error::Unavailable)?;
            if meta.remaining == 1 {
                self.db
                    .collection::<Document>(CHUNKS)
                    .delete_many(doc! {"messageId":&job.message_id})
                    .session(&mut tx)
                    .await
                    .map_err(err)?;
                self.db
                    .collection::<Document>(MESSAGES)
                    .delete_one(doc! {"_id":&job.message_id})
                    .session(&mut tx)
                    .await
                    .map_err(err)?;
            }
            writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}

#[cfg(test)]
mod tests;
