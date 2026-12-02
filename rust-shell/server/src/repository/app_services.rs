//! Metadata exposed by capabilities on an open app session.
use super::{
    presentation::{at, string, truth},
    storage_error, Error, Repository,
};
use crate::sandstorm_capnp::supervisor_capnp::supervisor_object_id;
use mongodb::bson::{doc, Document};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GrantSource {
    Session,
    Powerbox,
}

#[derive(Clone, PartialEq)]
pub(crate) struct IdentityGrant {
    pub(super) source: GrantSource,
    pub account: String,
    pub(super) template: Document,
}

impl IdentityGrant {
    pub(super) fn from_reference(
        account: &mongodb::bson::Bson,
        template: Document,
    ) -> Result<Self, Error> {
        let account = account
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(Error::GrainUnavailable)?;
        Ok(Self {
            account: account.into(),
            template,
            source: GrantSource::Powerbox,
        })
    }
}

pub(super) fn document(value: capnp::dynamic_value::Reader<'_>) -> Result<Document, Error> {
    let capnp::dynamic_value::Reader::Struct(value) = value else {
        unreachable!()
    };
    super::package_manifest::structure(value)
        .map_err(|_| Error::Invalid("Invalid capability metadata."))
}

impl Repository {
    pub(crate) async fn make_object_token(
        &self,
        grain: &str,
        reference: supervisor_object_id::Reader<'_, capnp::any_pointer::Owned>,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
        requirements: capnp::struct_list::Reader<
            '_,
            crate::sandstorm_capnp::supervisor_capnp::membrane_requirement::Owned,
        >,
    ) -> Result<String, Error> {
        let owner = document(owner.into())?;
        if grain.is_empty() || owner.len() != 1 {
            return Err(Error::Invalid("Invalid app object token."));
        }
        let invalid_id = || Error::Invalid("Invalid supervisor object ID.");
        let object_id = match reference.which().map_err(|_| invalid_id())? {
            supervisor_object_id::AppRef(pointer) => {
                let pointer = pointer.map_err(|_| invalid_id())?;
                doc! {"appRef": super::package_manifest::stored_pointer(pointer).map_err(|_| invalid_id())?}
            }
            supervisor_object_id::WakeLockNotification(id) => {
                if !matches!(owner.get("frontend"), Some(mongodb::bson::Bson::Null)) {
                    return Err(Error::Invalid("Wake locks require a frontend owner."));
                }
                doc! {"wakeLockNotification": i64::from(id)}
            }
        };
        let conditions = requirements
            .iter()
            .map(|r| document(r.into()))
            .collect::<Result<Vec<_>, _>>()?;
        let secret = super::new_sturdy_ref()?;
        let row = doc! {
            "_id": super::token_hash(&secret), "grainId": grain, "objectId": object_id,
            "owner": owner, "requirements": conditions, "created": mongodb::bson::DateTime::now(),
        };
        if at(&row, "objectId.wakeLockNotification").is_some() {
            self.stage_wake_acquire(grain, &secret, &row).await?;
        } else {
            self.db
                .collection::<Document>("apiTokens")
                .insert_one(row)
                .await
                .map_err(storage_error("core.make_object_token"))?;
        }
        Ok(secret)
    }

    pub(crate) async fn check_powerbox_grant(&self, template: &Document) -> Result<(), Error> {
        let mut snapshot = self.gateway_snapshot().await?;
        self.check_grant_conditions(&mut snapshot, template).await
    }

    pub(crate) async fn save_claimed_object(
        &self,
        template: &Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
        additional: capnp::struct_list::Reader<
            '_,
            crate::sandstorm_capnp::supervisor_capnp::membrane_requirement::Owned,
        >,
    ) -> Result<String, Error> {
        let mut template = template.clone();
        let requirements = template
            .get_array_mut("requirements")
            .map_err(|_| Error::GrainUnavailable)?;
        for requirement in additional {
            let condition = document(requirement.into())?.into();
            if !requirements.contains(&condition) {
                requirements.push(condition);
            }
        }
        self.save_grant(
            template,
            owner,
            GrantSource::Powerbox,
            super::new_sturdy_ref()?,
        )
        .await
    }
    pub(crate) async fn save_derived_object(
        &self,
        claim: &Document,
        provider: &str,
        object: capnp::any_pointer::Reader<'_>,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
        additional: capnp::struct_list::Reader<
            '_,
            crate::sandstorm_capnp::supervisor_capnp::membrane_requirement::Owned,
        >,
    ) -> Result<String, Error> {
        // This is a new app object. A parentToken would restore the original
        // object instead, so preserve that parent's authority as a requirement.
        let mut requirements = claim
            .get_array("requirements")
            .map_err(|_| Error::GrainUnavailable)?
            .clone();
        if let Some(parent) = claim.get("parentToken") {
            requirements.push(doc! {"tokenValid":parent}.into());
        }
        let reference = super::package_manifest::stored_pointer(object)
            .map_err(|_| Error::Invalid("Invalid supervisor object ID."))?;
        let mut template =
            doc! {"grainId":provider,"objectId":{"appRef":reference},"requirements":requirements};
        if let Some(deadline) = claim.get("expires") {
            template.insert("expires", deadline.clone());
        }
        self.save_claimed_object(&template, owner, additional).await
    }

    pub(super) async fn save_grant(
        &self,
        mut token: Document,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
        source: GrantSource,
        secret: String,
    ) -> Result<String, Error> {
        let owner = document(owner.into())?;
        if owner.len() != 1 || owner.contains_key("user") {
            return Err(Error::Invalid("Invalid owner for this capability."));
        }
        token.extend(doc!{"_id":super::token_hash(&secret),"owner":owner,"created":mongodb::bson::DateTime::now()});
        if source == GrantSource::Powerbox {
            super::writes::retry_aborted(|| self.insert_checked_grant(&token, None)).await?;
        } else {
            // Session use was authorized by the gateway. Its saved-token conditions
            // apply on restoration, including the account condition for shared visitors.
            self.db
                .collection::<Document>("apiTokens")
                .insert_one(token)
                .await
                .map_err(storage_error("context.save_identity"))?;
        }
        Ok(secret)
    }

    pub(super) async fn insert_checked_grant(
        &self,
        token: &Document,
        wake_provider: Option<&str>,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("context.save_session"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("context.save_begin"))?;
        if let Some(grain) = wake_provider {
            self.active_callback_grain(&mut tx, grain).await?;
        }
        if let Some(key) = super::presentation::at(token, "frontendRef.notificationHandle") {
            let key = key.as_str().ok_or(Error::GrainUnavailable)?;
            if let Some(holder) = at(token, "owner.grain.grainId").and_then(|v| v.as_str()) {
                self.fence_wake_grain(&mut tx, holder).await?;
            }
            let notice = self
                .db
                .collection::<Document>("notifications")
                .update_one(doc! {"_id":key}, doc! {"$inc":{"handleDropRevision":1}})
                .session(&mut tx)
                .await
                .map_err(storage_error("context.save_notification"))?;
            if notice.matched_count == 0 {
                return Err(Error::GrainUnavailable);
            }
        }
        self.check_grant_conditions(&mut tx, token).await?;
        self.db
            .collection::<Document>("apiTokens")
            .insert_one(token)
            .session(&mut tx)
            .await
            .map_err(storage_error("context.save_grant"))?;
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }
    pub(crate) async fn save_identity(
        &self,
        grant: &IdentityGrant,
        owner: crate::sandstorm_capnp::supervisor_capnp::api_token_owner::Reader<'_>,
    ) -> Result<String, Error> {
        self.save_grant(
            grant.template.clone(),
            owner,
            grant.source,
            super::new_sturdy_ref()?,
        )
        .await
    }
    pub async fn identity_profile(
        &self,
        grant: &IdentityGrant,
    ) -> Result<crate::read_model::Profile, Error> {
        let mut tx = self.gateway_snapshot().await?;
        if grant.source == GrantSource::Powerbox {
            self.check_grant_conditions(&mut tx, &grant.template)
                .await?;
        }
        let user = self
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":&grant.account})
            .session(&mut tx)
            .await
            .map_err(storage_error("context.identity_profile"))?
            .ok_or(Error::Unauthorized)?;
        let mut profile = self.profile_projection(&user);
        profile.picture_url = self.canonical_picture(&user, 24);
        Ok(profile)
    }
    pub async fn grain_owner_address(
        &self,
        grain: &super::GrainStart,
    ) -> Result<(String, Option<crate::read_model::AccountEmail>), Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("context.address"))?;
        self.grain_owner_address_in(&grain.owner, &mut tx).await
    }

    pub(super) async fn grain_owner_address_in(
        &self,
        owner: &str,
        tx: &mut mongodb::ClientSession,
    ) -> Result<(String, Option<crate::read_model::AccountEmail>), Error> {
        let user = self
            .db
            .collection::<Document>("users")
            .find_one(doc! {"_id":owner})
            .projection(doc! {"profile.name":1,"primaryEmail":1,"loginCredentials":1,"nonloginCredentials":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("context.owner"))?
            .ok_or(Error::GrainUnavailable)?;
        let fields = doc! {"unverifiedEmail":1,"services.google.email":1,"services.google.verified_email":1,
        "services.oidc.email":1,"services.oidc.email_verified":1,"services.email.email":1,
        "services.github.emails":1,"services.ldap.rawAttrs":1,"services.saml.email":1};
        let credentials = self
            .ordered_credentials_projection(&user, tx, Some(fields))
            .await?;
        let ldap_field = self.policy_setting(tx, "ldapEmailField").await?;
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
            emails.into_iter().find(|e| e.primary),
        ))
    }
    pub(crate) async fn grain_mailbox(
        &self,
        grain: &super::GrainStart,
    ) -> Result<(String, String), Error> {
        let grains = self.db.collection::<Document>("grains");
        let filter = doc! {"_id":&grain.grain,"userId":&grain.owner,"trashed":{"$exists":false},"suspended":{"$ne":true}};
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
        Ok((
            id,
            self.main_url
                .host_str()
                .ok_or(Error::Unavailable)?
                .to_owned(),
        ))
    }

    pub async fn grain_public_id(
        &self,
        grain: &super::GrainStart,
    ) -> Result<(String, String, String, bool), Error> {
        let (id, host) = self.grain_mailbox(grain).await?;
        let owner = self
            .find("users", doc! {"_id":&grain.owner})
            .await?
            .ok_or(Error::GrainUnavailable)?;
        let url = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard.replace('*', &id)
        );
        Ok((id, host, url, truth(at(&owner, "expires"))))
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;
    use crate::sandstorm_capnp::supervisor_capnp::claim_persistence;
    use mongodb::bson::DateTime;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn saved_descendant_retains_parent_authority_and_its_own_object_id() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let tokens = repo.db.collection::<Document>("apiTokens");
        tokens
            .insert_one(doc! {"_id":"claim-parent"})
            .await
            .unwrap();
        let until = DateTime::from_millis(DateTime::now().timestamp_millis() + 120_000);
        let claim = doc! {"parentToken":"claim-parent","expires":until,"requirements":[]};
        let mut message = capnp::message::Builder::new_default();
        let mut params = message.init_root::<claim_persistence::save_derived_params::Builder>();
        params
            .reborrow()
            .init_owner()
            .init_grain()
            .set_grain_id("requester");
        params
            .reborrow()
            .get_object_id()
            .set_as::<capnp::text::Owned>("derived")
            .unwrap();
        let params = params.into_reader();
        let secret = repo
            .save_derived_object(
                &claim,
                "provider",
                params.get_object_id(),
                params.get_owner().unwrap(),
                params.get_requirements().unwrap(),
            )
            .await
            .unwrap();
        let derived = tokens
            .find_one(doc! {"_id":super::super::token_hash(&secret)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(derived.get_str("grainId").unwrap(), "provider");
        assert_eq!(derived.get_datetime("expires").unwrap(), &until);
        assert!(!derived.contains_key("parentToken"));
        let bytes = derived
            .get_document("objectId")
            .unwrap()
            .get_binary_generic("appRef")
            .unwrap();
        let object =
            capnp::serialize::read_message(bytes.as_slice(), crate::transport::options()).unwrap();
        assert_eq!(
            object
                .get_root::<capnp::text::Reader>()
                .unwrap()
                .to_str()
                .unwrap(),
            "derived"
        );
        repo.check_powerbox_grant(&derived).await.unwrap();
        tokens
            .update_one(doc! {"_id":"claim-parent"}, doc! {"$set":{"revoked":true}})
            .await
            .unwrap();
        assert!(repo.check_powerbox_grant(&derived).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn failed_notification_admission_preserves_dismissal_ownership() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let now = DateTime::now();
        let until = DateTime::from_millis(now.timestamp_millis() + 120_000);
        let tokens = repo.db.collection::<Document>("apiTokens");
        let notices = repo.db.collection::<Document>("notifications");
        notices.insert_one(doc! {"_id":"notice"}).await.unwrap();
        let id = super::super::token_hash("temporary");
        tokens.insert_one(doc! {"_id":&id,"created":now,"expiresIfUnused":until,
            "frontendRef":{"notificationHandle":"notice"},"owner":{"clientPowerboxRequest":{"sessionId":"closed"}}}).await.unwrap();
        let requirement =
            doc! {"permissionsHeld":{"grainId":"grain","accountId":"account","permissions":[]}};
        let payload = mongodb::bson::serialize_to_vec(&doc! {
            "token":"temporary", "session":"closed","grain":"grain","requirement":&requirement,
            "template":{"frontendRef":{"notificationHandle":"notice"},"requirements":[requirement]}
        })
        .unwrap();
        assert!(
            crate::app_services::notification_handle::admit(repo.clone(), &payload)
                .await
                .is_err()
        );
        assert!(tokens
            .find_one(doc! {"_id":id,"expiresIfUnused":until})
            .await
            .unwrap()
            .is_some());
        assert!(notices
            .find_one(doc! {"_id":"notice","handleDropRevision":{"$exists":false}})
            .await
            .unwrap()
            .is_some());
    }
}
