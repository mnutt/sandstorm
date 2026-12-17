//! Grain creation eligibility shared by native restore's transaction boundaries.
//! Directory I/O is deliberately outside Mongo transactions; LDAP's refreshed
//! cachedStorageQuota is read again together with the account at publication.
use super::error::storage_error;
use super::{
    presentation::{at, string, truth},
    sessions::Account,
    unavailable, Error, Repository,
};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};

impl Repository {
    pub(super) async fn policy_setting(
        &self,
        tx: &mut ClientSession,
        id: &str,
    ) -> Result<Option<Bson>, Error> {
        super::observation::network_read("settings", id);
        Ok(self
            .db
            .collection::<Document>("settings")
            .find_one(doc! {"_id":id})
            .session(tx)
            .await
            .map_err(storage_error("grain_policy.policy_setting"))?
            .and_then(|mut row| row.remove("value")))
    }
    pub(super) async fn account_is_invited(
        &self,
        tx: &mut ClientSession,
        account: &Account,
    ) -> Result<bool, Error> {
        let user = &account.user;
        if string(user, "type") != "account" {
            return Ok(false);
        }
        if self.allow_uninvited || truth(user.get("expires")) || truth(user.get("signupKey")) {
            return Ok(true);
        }
        let membership = self.policy_setting(tx, "organizationMembership").await?;
        if let Some(Bson::Document(membership)) = membership {
            for credential in user
                .get_array("loginCredentials")
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Bson::as_document)
            {
                if let Some(credential) = self
                    .db
                    .collection::<Document>("users")
                    .find_one(doc! {"_id":string(credential,"id")})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain_policy.restore_invitation"))?
                {
                    if credential_in_organization(&membership, &credential) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
    async fn restore_invitation(
        &self,
        tx: &mut ClientSession,
        account: &Account,
    ) -> Result<(), Error> {
        if self.account_is_invited(tx, account).await? {
            Ok(())
        } else {
            Err(Error::RestoreInvitationRequired)
        }
    }
    async fn quota_enabled(
        &self,
        tx: &mut ClientSession,
        account: &Account,
    ) -> Result<bool, Error> {
        if super::admin_users::require_admin(&account.user).is_ok() {
            return Ok(false);
        }
        self.quotas_configured(tx).await
    }

    pub(super) async fn quotas_configured(&self, tx: &mut ClientSession) -> Result<bool, Error> {
        Ok(self.billing_enabled || truth(self.policy_setting(tx, "quotaEnabled").await?.as_ref()))
    }
    /// Check invitation before asking the external directory about this user.
    pub async fn restore_needs_ldap_refresh(&self, token: &str) -> Result<bool, Error> {
        crate::repository::writes::retry_aborted(|| self.restore_needs_ldap_refresh_once(token))
            .await
    }

    async fn restore_needs_ldap_refresh_once(&self, token: &str) -> Result<bool, Error> {
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let result = async {
            self.restore_invitation(&mut *tx, account).await?;
            Ok(self.quota_enabled(&mut *tx, account).await?
                && truth(
                    self.policy_setting(&mut *tx, "quotaLdapEnabled")
                        .await?
                        .as_ref(),
                )
                && truth(
                    self.policy_setting(&mut *tx, "quotaLdapAttribute")
                        .await?
                        .as_ref(),
                ))
        }
        .await;
        write.abort(result).await
    }
    pub(super) async fn check_restore_policy(
        &self,
        tx: &mut ClientSession,
        account: &Account,
    ) -> Result<(), Error> {
        self.restore_invitation(tx, account).await?;
        self.check_grain_quota(tx, account, false).await
    }

    pub(super) async fn check_grain_quota(
        &self,
        tx: &mut ClientSession,
        account: &Account,
        resuming: bool,
    ) -> Result<(), Error> {
        if !self.quota_enabled(tx, account).await? {
            return Ok(());
        }
        self.check_enabled_quota(tx, &account.account_id, &account.user, resuming)
            .await
    }

    pub(super) async fn check_start_quota(
        &self,
        tx: &mut ClientSession,
        owner: &str,
    ) -> Result<(), Error> {
        if !self.quotas_configured(tx).await? {
            return Ok(());
        }
        let user = self.db
            .collection::<Document>("users")
            .find_one(doc!{"_id":owner})
            .projection(doc!{"isAdmin":1,"expires":1,"plan":1,"planBonus":1,"experiments":1,"storageUsage":1,"rustShellStoragePending":1,"rustShellStorageEpoch":1,"rustShellWholeStorage":1,"rustLdapQuotaCheckedAt":1,"cachedStorageQuota":1,"referredAccountIds":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("grain_policy.owner_quota"))?
            .ok_or(Error::GrainUnavailable)?;
        if super::admin_users::require_admin(&user).is_ok() {
            return Ok(());
        }
        self.check_enabled_quota(tx, owner, &user, true).await
    }

    async fn check_enabled_quota(
        &self,
        tx: &mut ClientSession,
        owner: &str,
        user: &Document,
        resuming: bool,
    ) -> Result<(), Error> {
        let exceeded = || {
            if resuming {
                Error::Invalid("The owner is over the quota for running grains.")
            } else {
                Error::RestoreQuotaExceeded
            }
        };
        let quota = if truth(self.policy_setting(tx, "quotaLdapEnabled").await?.as_ref()) {
            if resuming
                && !super::ldap::quota_recent(user)
                && truth(
                    self.policy_setting(tx, "quotaLdapAttribute")
                        .await?
                        .as_ref(),
                )
            {
                return Err(Error::ResumeQuotaRefresh(owner.to_owned()));
            }
            Quota {
                grains: f64::INFINITY,
                storage: number_or_zero(user.get("cachedStorageQuota"))?,
            }
        } else if truth(user.get("expires")) {
            Quota {
                grains: 5.0,
                storage: 200_000_000.0,
            }
        } else {
            let plan_id = string(user, "plan");
            let plan_id = if plan_id.is_empty() { "free" } else { &plan_id };
            let plan = self
                .db
                .collection::<Document>("plans")
                .find_one(doc! {"_id":plan_id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_policy.check_restore_policy"))?
                .ok_or_else(unavailable)?;
            plan_quota(user, &plan)?
        };
        let threshold = (quota.grains * if resuming { 2.0 } else { 1.0 }).ceil();
        if threshold <= 0.0 {
            return Err(exceeded());
        }
        // Mongo's count and limit are signed 64-bit integers. A larger
        // threshold (including an unlimited plan) cannot be reached.
        if threshold < i64::MAX as f64 {
            let limit = threshold as u64;
            let count = self
                .db
                .collection::<Document>("grains")
                .count_documents(doc! {"userId":owner,"trashed":{"$exists":false}})
                .limit(limit)
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_policy.check_restore_policy"))?;
            if count >= limit {
                return Err(exceeded());
            }
            if !resuming {
                let mut remaining = limit - count;
                for (collection, filter) in [
                    (
                        "rustShellPendingGrainDeletes",
                        doc! {"ownerId":owner,"creating":true},
                    ),
                    (
                        "rustShellBackups",
                        doc! {"accountId":owner,"state":super::BackupState::Restoring},
                    ),
                ] {
                    let reserved = self
                        .db
                        .collection::<Document>(collection)
                        .count_documents(filter)
                        .limit(remaining)
                        .session(&mut *tx)
                        .await
                        .map_err(storage_error("grain_policy.reservations"))?;
                    if reserved >= remaining {
                        return Err(exceeded());
                    }
                    remaining -= reserved;
                }
            }
        }
        let mut used = number_or_zero(user.get("storageUsage"))?;
        let current = user
            .get_i64("rustShellStorageEpoch")
            .is_ok_and(|epoch| epoch >= self.storage_epoch);
        let pending = user.get_bool("rustShellStoragePending").unwrap_or(false);
        if !current && !pending {
            self.queue_storage_check(owner).await?;
        }
        if (!current || pending) && !user.get_bool("rustShellWholeStorage").unwrap_or(false) {
            let (total, missing) = self.local_storage_total(tx, owner).await?;
            let known = number(Some(&total))?;
            // Without a known source a legacy whole total may include more than
            // the local projection. Keep that evidence until the backend replies.
            used = if missing || !user.contains_key("rustShellWholeStorage") {
                used.max(known)
            } else {
                known
            };
        }
        if used != 0.0 && used >= quota.storage * if resuming { 1.2 } else { 1.0 } {
            return Err(exceeded());
        }
        Ok(())
    }
}

// Meteor splits on /\s*,\s*/. Only whitespace adjacent to commas is removed.
pub(super) fn organization_domains(domains: &str) -> impl Iterator<Item = &str> {
    let last = domains.matches(',').count();
    domains.split(',').enumerate().map(move |(i, domain)| {
        let domain = if i > 0 { domain.trim_start() } else { domain };
        if i < last {
            domain.trim_end()
        } else {
            domain
        }
    })
}

pub(super) fn credential_in_organization(membership: &Document, credential: &Document) -> bool {
    let enabled = |name: &str| truth(at(membership, &format!("{name}.enabled")));
    let email_domains = string(membership, "emailToken.domain");
    if enabled("emailToken") && !email_domains.is_empty() && truth(at(credential, "services.email"))
    {
        let email = string(credential, "services.email.email").to_lowercase();
        let domain = email.rsplit('@').next().unwrap_or("");
        // Match legacy precedence: an email credential that fails this check
        // does not fall through to another provider on the same credential.
        return organization_domains(&email_domains).any(|suffix| {
            if let Some(suffix) = suffix.strip_prefix('*') {
                suffix.starts_with('.') && domain.ends_with(suffix)
            } else {
                domain == suffix
            }
        });
    }
    for provider in ["ldap", "oidc", "saml"] {
        if enabled(provider) && truth(at(credential, &format!("services.{provider}"))) {
            return true;
        }
    }
    let domain = string(membership, "google.domain");
    enabled("google")
        && !domain.is_empty()
        && string(credential, "services.google.hd").to_lowercase() == domain
}

struct Quota {
    grains: f64,
    storage: f64,
}
fn number(value: Option<&Bson>) -> Result<f64, Error> {
    let value = match value {
        Some(Bson::Int32(n)) => f64::from(*n),
        Some(Bson::Int64(n)) => *n as f64,
        Some(Bson::Double(n)) => *n,
        _ => return Err(unavailable()),
    };
    if value.is_nan() {
        Err(unavailable())
    } else {
        Ok(value)
    }
}
fn number_or_zero(value: Option<&Bson>) -> Result<f64, Error> {
    if truth(value) {
        number(value)
    } else {
        Ok(0.0)
    }
}
fn plan_quota(user: &Document, plan: &Document) -> Result<Quota, Error> {
    let mut grains = number(plan.get("grains"))?;
    if string(plan, "_id") == "free" && truth(at(user, "experiments.freeGrainLimit")) {
        grains = number(at(user, "experiments.freeGrainLimit"))?;
    }
    let mut storage = number(plan.get("storage"))?;
    if grains > 0.0 {
        let referrals = user.get_array("referredAccountIds").map_or(0, Vec::len) as f64;
        let plan = string(user, "plan");
        if !plan.is_empty() && plan != "free" {
            storage += (referrals * 2e9).min(30e9);
        } else {
            storage += (referrals * 50e6).min(2e9);
            if referrals > 0.0 {
                grains = f64::INFINITY;
            }
        }
        grains += number_or_zero(at(user, "planBonus.grains"))?;
        storage += number_or_zero(at(user, "planBonus.storage"))?;
    }
    Ok(Quota { grains, storage })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn organization_credentials_match_legacy_precedence_and_domains() {
        let membership = doc! {"emailToken":{"enabled":true,"domain":"example.test, *.team.test"},"ldap":{"enabled":true},"google":{"enabled":true,"domain":"example.test"}};
        for email in ["A@EXAMPLE.TEST", "a@sub.team.test"] {
            assert!(credential_in_organization(
                &membership,
                &doc! {"services":{"email":{"email":email}}}
            ));
        }
        for email in ["a@badexample.test", "a@team.test"] {
            assert!(!credential_in_organization(
                &membership,
                &doc! {"services":{"email":{"email":email},"ldap":{}}}
            ));
        }
        assert!(credential_in_organization(
            &membership,
            &doc! {"services":{"ldap":{}}}
        ));
        assert!(credential_in_organization(
            &membership,
            &doc! {"services":{"google":{"hd":"EXAMPLE.TEST"}}}
        ));
        assert!(!credential_in_organization(
            &membership,
            &doc! {"services":{"google":{"email":"a@example.test"}}}
        ));
    }
    #[test]
    fn plans_include_experiments_and_only_eligible_bonuses() {
        let free = doc! {"_id":"free","grains":3,"storage":100};
        let user = doc! {"referredAccountIds":["one"],"planBonus":{"storage":5,"grains":2}};
        let quota = plan_quota(&user, &free).unwrap();
        assert_eq!(quota.grains, f64::INFINITY);
        assert_eq!(quota.storage, 50_000_105.0);
        let quota = plan_quota(&user, &doc! {"_id":"free","grains":0,"storage":100}).unwrap();
        assert_eq!(quota.grains, 0.0);
        assert_eq!(quota.storage, 100.0);
        let quota = plan_quota(&doc! {"experiments":{"freeGrainLimit":7}}, &free).unwrap();
        assert_eq!(quota.grains, 7.0);
        let quota = plan_quota(&doc! {"experiments":{"freeGrainLimit":0}}, &free).unwrap();
        assert_eq!(quota.grains, 3.0);
        let quota = plan_quota(
            &doc! {"plan":"paid","referredAccountIds":vec!["referral";20]},
            &doc! {"_id":"paid","grains":10,"storage":100},
        )
        .unwrap();
        assert_eq!(quota.grains, 10.0);
        assert_eq!(quota.storage, 30_000_000_100.0);
        assert!(plan_quota(&doc! {}, &doc! {"grains":f64::NAN,"storage":100}).is_err());
    }
}

#[cfg(test)]
mod quota_tests;
