use super::error::storage_error;
use super::presentation::{at, string};
use super::{hash, unavailable, Error, Repository};
use crate::read_model::{Profile, ProfileEdit};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::{
    bson::{doc, spec::BinarySubtype, Binary, Bson, Document},
    options::ReturnDocument,
};
use sha2::{Digest, Sha256};

fn image_type(content: &[u8]) -> Result<&'static str, Error> {
    if content.len() > 65536 {
        return Err(Error::Invalid(
            "Picture too large; please use an image under 64 KiB.",
        ));
    }
    if content.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("image/png")
    } else if content.starts_with(b"\xff\xd8\xff") {
        Ok("image/jpeg")
    } else {
        Err(Error::Invalid("Image must be PNG or JPEG."))
    }
}

pub(crate) enum PictureTarget {
    Profile(String),
    LoginLogo,
}

impl Repository {
    pub(super) fn profile_projection(&self, user: &Document) -> Profile {
        let canonical_picture = self.canonical_picture(user, 256);
        let version = hash(
            &serde_json::json!([
                at(user, "profile.name").and_then(Bson::as_str),
                at(user, "profile.handle").and_then(Bson::as_str),
                at(user, "profile.pronoun").and_then(Bson::as_str),
                canonical_picture,
            ])
            .to_string(),
        );
        let pronoun = string(user, "profile.pronoun");
        Profile {
            name: string(user, "profile.name"),
            handle: string(user, "profile.handle"),
            pronoun: if pronoun.is_empty() {
                "neutral".into()
            } else {
                pronoun
            },
            picture_url: self.picture(user),
            version,
        }
    }

    pub async fn profile(&self, token: &str) -> Result<Profile, Error> {
        let account = self.authorize(token).await?;
        let profile = self.profile_projection(&account.user);
        self.authorize(token).await?;
        Ok(profile)
    }

    pub async fn update_profile(&self, token: &str, edit: ProfileEdit) -> Result<Profile, Error> {
        let mut handle = edit.handle.bytes();
        let valid_handle = handle
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
            && handle.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if edit.name.trim().is_empty()
            || !valid_handle
            || !matches!(
                edit.pronoun.as_str(),
                "male" | "female" | "neutral" | "robot"
            )
        {
            return Err(Error::Invalid(
                "Enter a name, a lowercase handle, and a valid pronoun option.",
            ));
        }
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let outcome = async {
            if !edit.expected_version.is_empty()
                && self.profile_projection(&account.user).version != edit.expected_version
            {
                return Err(Error::Invalid(
                    "Your profile changed. Refresh before saving.",
                ));
            }
            let fields = doc! {
                "profile.name": edit.name,
                "profile.handle": edit.handle,
                "profile.pronoun": edit.pronoun,
                "hasCompletedSignup": true,
            };
            let updated = self
                .db
                .collection::<Document>("users")
                .find_one_and_update(doc! {"_id": &account.account_id}, doc! {"$set": fields})
                .return_document(ReturnDocument::After)
                .session(&mut *transaction)
                .await
                .map_err(storage_error("profile.update_profile"))?
                .ok_or_else(unavailable)?;
            Ok(self.profile_projection(&updated))
        }
        .await;
        write.finish(outcome).await
    }

    pub async fn update_picture(&self, token: &str, content: Vec<u8>) -> Result<(), Error> {
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let result = self
            .replace_picture(
                transaction,
                &PictureTarget::Profile(account.account_id.clone()),
                &content,
            )
            .await;
        write.finish(result).await
    }

    pub(crate) async fn consume_picture_upload(
        &self,
        id: &str,
    ) -> Result<Option<PictureTarget>, Error> {
        let Some(token) = self
            .db
            .collection::<Document>("assetUploadTokens")
            .find_one_and_delete(doc! {"_id":id})
            .projection(doc! {"purpose":1,"expires":1})
            .await
            .map_err(storage_error("assets.upload_token"))?
        else {
            return Ok(None);
        };
        if !token
            .get_datetime("expires")
            .is_ok_and(|e| *e >= mongodb::bson::DateTime::now())
        {
            return Ok(None);
        }
        let purpose = token.get_document("purpose").map_err(|_| unavailable())?;
        if purpose.len() != 1 {
            return Err(unavailable());
        }
        match (
            at(purpose, "profilePicture.userId").and_then(Bson::as_str),
            purpose.get_document("loginLogo").is_ok(),
        ) {
            (Some(id), false) if !id.is_empty() => Ok(Some(PictureTarget::Profile(id.to_owned()))),
            (None, true) => Ok(Some(PictureTarget::LoginLogo)),
            _ => Err(unavailable()),
        }
    }

    pub(crate) async fn finish_picture_upload(
        &self,
        target: &PictureTarget,
        content: &[u8],
    ) -> Result<(), Error> {
        super::writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("assets.upload"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("assets.upload"))?;
            self.replace_picture(&mut tx, target, content).await?;
            super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    pub(super) async fn replace_picture(
        &self,
        transaction: &mut mongodb::ClientSession,
        target: &PictureTarget,
        content: &[u8],
    ) -> Result<(), Error> {
        let mime_type = image_type(content)?;
        // Match addStaticAsset's hash (undefined encoding is literally "undefined").
        let mut digest = Sha256::new();
        digest.update(format!("{mime_type}\nundefined\n"));
        digest.update(content);
        let hash = STANDARD.encode(digest.finalize());
        let assets = self.db.collection::<Document>("staticAssets");
        let existing = assets
            .find_one_and_update(
                doc! {"hash":&hash,"refcount":{"$gte":1}},
                doc! {"$inc":{"refcount":1}},
            )
            .projection(doc! {"_id":1})
            .session(&mut *transaction)
            .await
            .map_err(storage_error("profile.update_picture"))?;
        let id = match existing {
            Some(asset) => string(&asset, "_id"),
            None => {
                let mut random = [0u8; 16];
                getrandom::fill(&mut random).map_err(|_| unavailable())?;
                let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                assets
                    .insert_one(
                        doc! {"_id":&id,"hash":hash,"refcount":1,"mimeType":mime_type,
                        "content":Binary{subtype:BinarySubtype::Generic,bytes:content.to_vec()}},
                    )
                    .session(&mut *transaction)
                    .await
                    .map_err(storage_error("profile.update_picture"))?;
                id
            }
        };
        let (collection, selector, field, upsert) = match target {
            PictureTarget::Profile(user) => ("users", doc! {"_id":user}, "profile.picture", false),
            PictureTarget::LoginLogo => (
                "settings",
                doc! {"_id":"whitelabelCustomLogoAssetId"},
                "value",
                true,
            ),
        };
        let previous = self
            .db
            .collection::<Document>(collection)
            .find_one_and_update(selector, doc! {"$set": {field:&id}})
            .upsert(upsert)
            .projection(doc! {field:1})
            .session(&mut *transaction)
            .await
            .map_err(storage_error("profile.update_picture"))?;
        if previous.is_none() && !upsert {
            return Err(unavailable());
        }
        let old = previous
            .as_ref()
            .map(|row| string(row, field))
            .unwrap_or_default();
        self.release_picture(transaction, &old).await
    }

    pub(super) async fn release_picture(
        &self,
        transaction: &mut mongodb::ClientSession,
        old: &str,
    ) -> Result<(), Error> {
        let assets = self.db.collection::<Document>("staticAssets");
        if !old.is_empty() {
            assets
                .update_one(
                    doc! {"_id":old,"refcount":{"$gt":0}},
                    doc! {"$inc":{"refcount":-1}},
                )
                .session(&mut *transaction)
                .await
                .map_err(storage_error("profile.update_picture"))?;
            assets
                .delete_one(doc! {"_id":old,"refcount":{"$lte":0}})
                .session(&mut *transaction)
                .await
                .map_err(storage_error("profile.update_picture"))?;
        }
        Ok(())
    }
}
