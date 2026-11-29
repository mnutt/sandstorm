//! Metadata exposed by capabilities on an open app session.
use super::{
    presentation::{at, string, truth},
    storage_error, AppLaunch, Error, Repository,
};
use mongodb::bson::{doc, Document};

impl Repository {
    pub(crate) async fn save_session_identity(
        &self,
        launch: &AppLaunch,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        use capnp::dynamic_value::Reader;
        let Reader::Struct(value) = owner.into() else {
            unreachable!()
        };
        let owner = super::package_manifest::structure(value)
            .map_err(|_| Error::Invalid("Invalid identity owner."))?;
        if owner.len() != 1 || owner.contains_key("user") {
            return Err(Error::Invalid("Invalid owner for a saved identity."));
        }
        let mut token = launch.session_identity_template()?;
        let secret = super::new_sturdy_ref()?;
        token.extend(doc!{"_id":super::token_hash(&secret),"owner":owner,"created":mongodb::bson::DateTime::now()});
        self.db
            .collection::<Document>("apiTokens")
            .insert_one(token)
            .await
            .map_err(storage_error("context.save_identity"))?;
        Ok(secret)
    }

    pub async fn visitor_profile(
        &self,
        launch: &AppLaunch,
    ) -> Result<crate::read_model::Profile, Error> {
        let account = launch.account.as_ref().ok_or(Error::Unauthorized)?;
        self.identity_profile(account).await
    }
    pub async fn identity_profile(
        &self,
        account: &str,
    ) -> Result<crate::read_model::Profile, Error> {
        let user = self
            .find("users", doc! {"_id":account})
            .await?
            .ok_or(Error::Unauthorized)?;
        let mut profile = self.profile_projection(&user);
        profile.picture_url = self.canonical_picture(&user, 24);
        Ok(profile)
    }
    pub async fn grain_owner_address(
        &self,
        launch: &AppLaunch,
    ) -> Result<(String, Option<String>), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("context.address"))?;
        let user = self
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":&launch.start.owner})
            .session(&mut tx)
            .await
            .map_err(storage_error("context.owner"))?
            .ok_or(Error::GrainUnavailable)?;
        let credentials = self.ordered_credentials(&user, &mut tx).await?;
        let ldap_field = self.policy_setting(&mut tx, "ldapEmailField").await?;
        let emails = super::account_settings::account_emails(
            &credentials,
            &string(&user, "primaryEmail"),
            ldap_field
                .as_ref()
                .and_then(|s| s.as_str())
                .unwrap_or("mail"),
        );
        Ok((
            string(&user, "profile.name"),
            emails.into_iter().find(|e| e.primary).map(|e| e.email),
        ))
    }
    pub async fn grain_public_id(
        &self,
        launch: &AppLaunch,
    ) -> Result<(String, String, String, bool), Error> {
        let grains = self.db.collection::<Document>("grains");
        let filter = doc! {"_id":&launch.start.grain,"userId":&launch.start.owner,"trashed":{"$exists":false},"suspended":{"$ne":true}};
        let id = loop {
            let grain = grains
                .find_one(filter.clone())
                .projection(doc! {"publicId":1})
                .await
                .map_err(storage_error("context.public_id"))?
                .ok_or(Error::GrainUnavailable)?;
            if grain.contains_key("publicId") {
                break grain
                    .get_str("publicId")
                    .map_err(|_| Error::GrainUnavailable)?
                    .to_owned();
            }
            // Twenty lowercase hostname characters with 100 bits of entropy.
            let mut random = [0; 20];
            getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
            let candidate: String = random
                .iter()
                .map(|b| b"abcdefghijklmnopqrstuvwxyz234567"[(b & 31) as usize] as char)
                .collect();
            let mut unassigned = filter.clone();
            unassigned.insert("publicId", doc! {"$exists":false});
            match grains
                .update_one(unassigned, doc! {"$set":{"publicId":&candidate}})
                .await
            {
                Ok(result) if result.matched_count == 1 => break candidate,
                Ok(_) => continue,
                Err(e) if matches!(e.kind.as_ref(), mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(w)) if w.code == 11000) => {
                    continue
                }
                Err(e) => return Err(storage_error("context.assign")(e)),
            }
        };
        let owner = self
            .find("users", doc! {"_id":&launch.start.owner})
            .await?
            .ok_or(Error::GrainUnavailable)?;
        let url = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard.replace('*', &id)
        );
        Ok((
            id,
            self.main_url
                .host_str()
                .ok_or(Error::Unavailable)?
                .to_owned(),
            url,
            truth(at(&owner, "expires")),
        ))
    }
}
