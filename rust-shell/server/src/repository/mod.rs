//! Mongo is a storage adapter, not part of the browser capability contract.
//! During coexistence, reads and linked-session revocation live here; application
//! unported mutations continue through their named Meteor owners.
mod observation;
pub(crate) use observation::{NetworkWatch, Observation};
mod assets;
pub(crate) use presentation::public_identicon;
mod records;
pub use records::BackupState;
mod error;
use error::storage_error;
pub use error::StorageFailure;
mod backups;
mod cleanup_deadlines;
mod cleanup_pages;
mod file_cleanup;
pub(crate) use cleanup_pages::{cleanup_backend_id, CleanupPage, CLEANUP_PAGE_SIZE};
mod restores;

use crate::domain::BackupInfo;
pub use assets::ImageKind;
mod api_hosts;
mod api_tokens;
pub(crate) use api_tokens::ApiOpenError;
mod app_services;
pub(crate) use app_services::IdentityGrant;
mod powerbox;
pub(crate) use powerbox::network::NetworkChoice;
pub use powerbox::PowerboxDelivery;
pub(crate) use powerbox::{
    CandidateCursor, Claim, EmailCapability, EmailQuery, EmailVerifier, GrainMatches, OfferedView,
    ServiceChoice,
};
pub(crate) use powerbox::{HttpAuth, HttpChoice, HttpGrant, SavedDriver};
pub(crate) use powerbox::{ViewOffer, ViewOfferLease};
mod grain_deletion;
mod grain_log;
mod grain_management;
mod grain_policy;
mod grain_sessions;
mod grain_storage;
pub(crate) mod inbound_mail;
mod scheduled_jobs;
mod scheduled_task_list;
pub(crate) use scheduled_task_list::TaskPage;
mod transfers;
pub(crate) use transfers::{Transfer, TransferCopy, TransferData};
mod trash_expiry;
pub(crate) use scheduled_jobs::{JobOutcome, JobRegistration, JobRun};
mod shared_links;
mod standalone;
pub use shared_links::SharedRenewal;
pub(crate) use shared_links::{LinkScope, SharedMount};
mod sharing;
pub use grain_sessions::{AppLaunch, GrainStart};
pub(crate) use grain_sessions::{BearerAdmission, Resume, SessionProof};
pub use sharing::GrantChange;
mod grain_titles;

mod app_updates;
mod maintenance;
pub use maintenance::MaintenanceJob;
mod installation_confirmation;
mod installation_upgrade;
pub(crate) use installation_upgrade::UpgradeShutdown;
mod package_cleanup;
pub use app_updates::AppIndexEntry;
pub(crate) mod dev_packages;
mod package_install;
mod package_manifest;
pub use package_install::PackageJob;
mod activity;
mod admin_appsnet;
mod admin_certs;
mod admin_config;
mod admin_identity;
mod admin_monitor;
#[cfg(test)]
mod admin_rpc_tests;
mod admin_users;
mod installations;
mod invitations;
#[cfg(test)]
mod organization_tests;
#[cfg(test)]
mod test_replica;
#[cfg(test)]
mod test_rpc;
mod user_directory;
pub(crate) use user_directory::DirectoryOptions;
mod account_purge;
mod suspension;
pub(crate) use admin_users::ManagedUser;
mod lists;
mod notification_details;
mod notifications;
pub(crate) use activity::{ActivitySession, GrainActivity};
pub use notifications::WakeLock;
mod account_settings;
mod authentication_settings;
mod credential_linking;
mod email_credentials;
mod email_delivery;
pub(crate) use email_delivery::MailOrigin;
mod github;
mod google;
mod ldap;
mod login;
pub use login::LoginSession;
mod oauth;
pub use oauth::ProviderIdentity;
mod oidc;
#[cfg(test)]
mod oidc_tests;
mod presentation;
mod profile;
mod saml;
mod saml_flow;
mod saml_metadata;
mod saml_slo;
mod schema;
mod sessions;
pub(crate) use sessions::LOGIN_LIFETIME_SECONDS;
pub(crate) mod setup;
mod snapshot;
pub(crate) use snapshot::{ProjectionWatch, RootWatch};
mod template_grant;
#[cfg(test)]
mod tests;
mod tls;
pub(crate) use tls::TlsKeys;
mod writes;

use crate::read_model::{AccountInfo, AppList, GrainQuery, SessionInfo, Snapshot};
use futures::TryStreamExt;
use mongodb::{
    bson::{doc, Document},
    Client, Database,
};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

pub struct Repository {
    storage_epoch: i64,
    resume_quota_locks: [tokio::sync::Mutex<()>; 32],
    saml_signer_cache: saml_slo::SignerCache,
    db: Database,
    main_url: reqwest::Url,
    billing_enabled: bool,
    allow_uninvited: bool,
    static_prefix: String,
    wildcard: String,
    network_watches: Arc<observation::NetworkWatches>,
    observation_owner: watch::Sender<()>,
    account_notices: Arc<observation::KeyedSignals>,
    session_readiness: Arc<observation::KeyedSignals>,
    upload_changes: Arc<observation::KeyedSignals>,
    grain_session_changes: watch::Sender<Observation>,
    grain_list_changes: watch::Sender<Observation>,
    notification_list_changes: watch::Sender<Observation>,
    changes: watch::Sender<Observation>,
    configuration_dirty: watch::Sender<()>,
    configuration: watch::Sender<serde_json::Value>,
    tls_changes: watch::Sender<Observation>,
    installation_changes: watch::Sender<Observation>,
    installation_events: tokio::sync::broadcast::Sender<installations::InstallChange>,
    file_changes: cleanup_pages::FileChanges,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Storage(StorageFailure),
    Unavailable,
    Unauthorized,
    NotFound,
    Forbidden,
    AdminRequired,
    OrganizationMembershipRequired,
    OrganizationDeletionDenied,
    CredentialNotOwned,
    InvalidEmailCode,
    GrainUnavailable,
    AppNotInstalled,
    DevAppNotMounted,
    GrainOwnerRequired,
    GrantNotEditable,
    GrantChanged,
    SharedLinkUnavailable,
    GuestAccessDisabled,
    GrainNotTrashed,
    BackupOwnerRequired,
    BackupUnavailable,
    RestoreInvitationRequired,
    InstallInvitationRequired,
    PackageUploadForbidden,
    PackageSourceForbidden,
    RestoreQuotaExceeded,
    ResumeQuotaRefresh(String),
    Invalid(&'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Storage(failure) if failure.kind == error::StorageFailureKind::CommitUnknown => {
                "Could not confirm the operation. Check its current status before trying again."
            }
            Self::ResumeQuotaRefresh(_) => "The grain quota changed. Try opening the grain again.",
            Self::Storage(_) | Self::Unavailable => "The database is temporarily unavailable.",
            Self::Invalid(message) => message,
            Self::BackupOwnerRequired => "Only the owner can back up this grain.",
            Self::InstallInvitationRequired => "Your account needs an invitation before you can install apps. Ask the server administrator to grant you access.",
            Self::PackageUploadForbidden => "Only eligible, non-demo accounts can upload custom apps.",
            Self::PackageSourceForbidden => "Demo and free accounts may only install apps from the Sandstorm app index.",
            Self::RestoreInvitationRequired => "You must be invited to restore backups.",
            Self::RestoreQuotaExceeded => {
                "You are out of storage space or grains. Free some space before restoring a backup."
            }
            Self::BackupUnavailable => "Backup is no longer available.",
            Self::GrainNotTrashed => "Move the grain to Trash before deleting it.",
            Self::GuestAccessDisabled => "This server requires you to sign in and reveal your identity.",
            Self::SharedLinkUnavailable => "This sharing link is no longer available.",
            Self::GrantChanged => "This grant changed. Refresh and reopen the editor.",
            Self::GrantNotEditable => "This grant cannot be changed by this account.",
            Self::GrainOwnerRequired => "Only the owner can restart this grain.",
            Self::AppNotInstalled => "This app is not installed.",
            Self::DevAppNotMounted => "This development app is not currently mounted.",
            Self::GrainUnavailable => "This grain is no longer in your list.",
            Self::NotFound => "Notification id not found.",
            Self::InvalidEmailCode => "Invalid authentication code.",
            Self::CredentialNotOwned => "Credential does not belong to this account.",
            Self::OrganizationMembershipRequired => "User not in organization.",
            Self::OrganizationDeletionDenied => "Organization members must ask an administrator to delete their account.",
            Self::AdminRequired => "Administrator access is required.",
            Self::Forbidden => "Notification does not belong to current user.",
            Self::Unauthorized => "Sign in to Sandstorm again.",
        })
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}
pub(super) fn unavailable() -> Error {
    Error::Unavailable
}
pub(super) fn denied() -> Error {
    Error::Unauthorized
}
/// Meteor Random.id uses this alphabet and excludes ambiguous characters.
pub(crate) fn random_id(length: usize) -> Result<String, getrandom::Error> {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTWXYZabcdefghijkmnopqrstuvwxyz";
    let mut result = String::with_capacity(length);
    while result.len() < length {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)?;
        for b in bytes {
            if usize::from(b) < 256 - 256 % ALPHABET.len() {
                result.push(ALPHABET[usize::from(b) % ALPHABET.len()] as char);
                if result.len() == length {
                    break;
                }
            }
        }
    }
    Ok(result)
}
pub(crate) fn new_sturdy_ref() -> Result<String, Error> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
pub(crate) fn token_hash(value: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    STANDARD.encode(Sha256::digest(value.as_bytes()))
}

pub(super) fn hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub struct StandaloneSchema {
    pub testing: bool,
    pub dev_accounts: bool,
}

impl Repository {
    pub(crate) fn primary_origin(&self) -> String {
        self.main_url.origin().ascii_serialization()
    }

    pub fn subscribe_file_changes(&self) -> watch::Receiver<bool> {
        self.file_changes.subscribe()
    }

    #[cfg(test)]
    pub async fn connect(
        uri: &str,
        main_url: &str,
        wildcard: &str,
        billing_enabled: bool,
        allow_uninvited: bool,
    ) -> Result<Arc<Self>, Error> {
        Self::connect_with_schema(
            uri,
            main_url,
            wildcard,
            billing_enabled,
            allow_uninvited,
            None,
        )
        .await
    }

    pub async fn connect_with_schema(
        uri: &str,
        main_url: &str,
        wildcard: &str,
        billing_enabled: bool,
        allow_uninvited: bool,
        standalone: Option<StandaloneSchema>,
    ) -> Result<Arc<Self>, Error> {
        let mut options = mongodb::options::ClientOptions::parse(uri)
            .await
            .map_err(storage_error("mod.connect"))?;
        options.server_selection_timeout = Some(Duration::from_secs(5));
        let db_name = options
            .default_database
            .clone()
            .unwrap_or_else(|| "meteor".into());
        let client = Client::with_options(options).map_err(storage_error("connect.client"))?;
        let main_url = reqwest::Url::parse(main_url).map_err(|_| unavailable())?;
        let static_prefix = format!(
            "{}://{}",
            main_url.scheme(),
            wildcard.replace('*', "static")
        );
        let (changes, _) = watch::channel(Observation::default());
        let (tls_changes, _) = watch::channel(Observation::default());
        let file_changes = cleanup_pages::FileChanges::default();
        let (installation_changes, _) = watch::channel(Observation::default());
        let (observation_owner, _) = watch::channel(());
        let mut repo = Self {
            storage_epoch: 0,
            resume_quota_locks: Default::default(),
            saml_signer_cache: Default::default(),
            observation_owner,
            account_notices: Default::default(),
            session_readiness: Default::default(),
            upload_changes: Default::default(),
            db: client.database(&db_name),
            main_url,
            billing_enabled,
            allow_uninvited,
            static_prefix,
            wildcard: wildcard.to_owned(),
            network_watches: Default::default(),
            grain_session_changes: watch::channel(Observation::default()).0,
            grain_list_changes: watch::channel(Observation::default()).0,
            notification_list_changes: watch::channel(Observation::default()).0,
            changes,
            configuration_dirty: watch::channel(()).0,
            configuration: watch::channel(serde_json::Value::Null).0,
            tls_changes,
            installation_changes,
            installation_events: tokio::sync::broadcast::channel(128).0,
            file_changes,
        };
        if let Some(schema) = standalone {
            repo.initialize_schema(schema.testing, schema.dev_accounts)
                .await?;
            repo.adopt_classic_package_jobs().await?;
        }
        repo.ensure_indexes().await?;
        repo.storage_epoch = repo.begin_storage_epoch().await?;
        let repo = Arc::new(repo);
        // Earlier native issuers stored only milliseconds. The existing TTL
        // index covers missing expiresAt keys, including on subsequent starts.
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .update_many(
                doc! {"expiresAt":null,"expires":{"$type":"long"}},
                vec![doc! {"$set":{"expiresAt":{"$toDate":"$expires"}}}],
            )
            .await
            .map_err(storage_error("sessions.backfill_expiry"))?;
        let dirty = repo.configuration_dirty.subscribe();
        let observer = Arc::downgrade(&repo);
        let mut lifetime = repo.observation_owner.subscribe();
        let db = repo.db.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = lifetime.changed() => {},
                _ = Self::refresh_configuration(observer.clone(), dirty) => {},
                _ = Self::observe(observer, db) => {},
            }
        });
        Ok(repo)
    }

    async fn ensure_indexes(&self) -> Result<(), Error> {
        use mongodb::{options::IndexOptions, IndexModel};
        self.ensure_file_cleanup_indexes().await?;
        self.ensure_package_job_indexes().await?;
        self.ensure_inbound_mail_indexes().await?;
        for (name, field, ttl) in [
            (
                "desktopNotifications",
                "creationDate",
                Duration::from_secs(30),
            ),
            ("rustShellSamlAttempts", "expires", Duration::ZERO),
            ("rustShellLoginGrants", "expires", Duration::ZERO),
            ("rustShellTransfers", "expires", Duration::ZERO),
            ("rustShellLinkedSessions", "expiresAt", Duration::ZERO),
            ("rustShellStandaloneLogins", "expires", Duration::ZERO),
            ("sessions", "rustNativeExpiresAt", Duration::ZERO),
        ] {
            self.db
                .collection::<Document>(name)
                .create_index(
                    IndexModel::builder()
                        .keys(doc! {(field):1})
                        .options(IndexOptions::builder().expire_after(ttl).build())
                        .build(),
                )
                .await
                .map_err(storage_error("indexes.expiry"))?;
        }
        self.db
            .collection::<Document>("apiTokens")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"created":1})
                    .options(
                        IndexOptions::builder()
                            .name("rust_temporary_powerbox_created".to_owned())
                            .partial_filter_expression(powerbox::temporary::owners())
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.temporary_powerbox"))?;
        self.db
            .collection::<Document>("apiTokens")
            .create_index(
                IndexModel::builder()
                    .keys(
                        doc! {"rustCollectionVariant.slot":1,"rustCollectionVariant.generation":-1},
                    )
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(
                                doc! {"rustCollectionVariant.slot":{"$exists":true}},
                            )
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.collection_variants"))?;
        for (collection, field) in [
            ("users", "rustShellStoragePending"),
            ("rustShellPendingGrainDeletes", "ownerId"),
            ("scheduledJobs", "grainId"),
            ("rustShellPendingWakeAcquires", "deadline"),
            ("rustShellPendingWakeAcquires", "grain"),
            ("grains", "rustPendingUpgrade"),
            ("rustShellStandaloneLogins", "cookie"),
            ("apiTokens", "frontendRef.notificationHandle"),
            ("apiTokens", "expiresIfUnused"),
            ("rustShellLinkedSessions", "saml.subject"),
            ("rustShellLinkedSessions", "accountId"),
            ("rustShellLoginGrants", "accountId"),
            ("rustShellTransfers", "id"),
            ("rustShellTransfers", "data.hash"),
            ("sessions", "userId"),
            ("rustShellSamlAttempts", "samlSubject"),
            ("sessions", "rustSharedLogin"),
            ("sessions", "rustStandaloneLogin"),
            ("sessions", "rustOwnerLogin"),
            ("sessions", "rustRecipientLogin"),
            ("sessions", "powerboxRequest.requestingSession"),
            ("rustShellPendingPowerboxResults", "checkAt"),
        ] {
            self.db
                .collection::<Document>(collection)
                .create_index(
                    IndexModel::builder()
                        .keys(doc! {(field):1})
                        .options(IndexOptions::builder().sparse(true).build())
                        .build(),
                )
                .await
                .map_err(storage_error("indexes.session_lookup"))?;
        }
        self.db
            .collection::<Document>("grains")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"publicId":1})
                    .options(
                        IndexOptions::builder()
                            .name("unique_grain_public_id".to_owned())
                            .unique(true)
                            .partial_filter_expression(doc! {"publicId":{"$type":"string"}})
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.grain_public_id"))?;
        // Keyset scans for owned and received Powerbox candidates.
        for (collection, keys) in [
            ("grains", doc! {"userId":1,"_id":1}),
            ("contacts", doc! {"ownerId":1,"accountId":1}),
            ("apiTokens", doc! {"owner.user.accountId":1,"grainId":1}),
        ] {
            self.db
                .collection::<Document>(collection)
                .create_index(IndexModel::builder().keys(keys).build())
                .await
                .map_err(storage_error("indexes.powerbox_candidates"))?;
        }
        self.db
            .collection::<Document>("apiTokens")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"grainId":1,"owner.user.accountId":1,"created":1,"_id":1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(
                                doc! {"owner.user.accountId":{"$exists":true}},
                            )
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.recipient_grants"))?;
        self.db
            .collection::<Document>("apiTokens")
            .create_indexes([
                IndexModel::builder()
                    .keys(doc! {"grainId":1,"accountId":1,"parentToken":1})
                    .build(),
                IndexModel::builder()
                    .keys(doc! {"grainId":1,"parentToken":1})
                    .build(),
            ])
            .await
            .map_err(storage_error("indexes.sharing_edges"))?;
        self.db
            .collection::<Document>("notifications")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"grainId":1})
                    .options(
                        IndexOptions::builder()
                            .name("ongoing_by_grain".to_owned())
                            .partial_filter_expression(doc! {"ongoing":{"$type":"string"}})
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.producer_wakes"))?;
        // Older bell records can share a group. Index them for adoption, and
        // enforce uniqueness only on groups that native delivery has claimed.
        let group = doc! {"userId":1,"grainId":1,"eventType":1,"path":1,"threadPath":1};
        let mut lookup = group.clone();
        lookup.extend(doc! {"nativeBackgroundGroup":-1,"_id":1});
        let mut session_group = group.clone();
        session_group.extend(doc! {"initiatingAccount":1,"initiatorAnonymous":1});
        let mut session_lookup = session_group.clone();
        session_lookup.extend(doc! {"nativeSessionGroup":-1,"_id":1});
        self.db
            .collection::<Document>("notifications")
            .create_indexes([
                IndexModel::builder()
                    .keys(doc! {"userId":1,"isUnread":1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(doc! {"isUnread":true})
                            .build(),
                    )
                    .build(),
                IndexModel::builder()
                    .keys(lookup)
                    .options(
                        IndexOptions::builder()
                            .name("activity_group_lookup".to_owned())
                            .partial_filter_expression(doc! {"eventType":{"$exists":true}})
                            .build(),
                    )
                    .build(),
                IndexModel::builder()
                    .keys(session_lookup)
                    .options(
                        IndexOptions::builder()
                            .name("session_activity_group_lookup".to_owned())
                            .partial_filter_expression(doc! {"eventType":{"$exists":true}})
                            .build(),
                    )
                    .build(),
                IndexModel::builder()
                    .keys(session_group)
                    .options(
                        IndexOptions::builder()
                            .name("unique_session_activity_group".to_owned())
                            .unique(true)
                            .partial_filter_expression(doc! {"nativeSessionGroup":true})
                            .build(),
                    )
                    .build(),
                IndexModel::builder()
                    .keys(group)
                    .options(
                        IndexOptions::builder()
                            .name("unique_native_activity_group".to_owned())
                            .unique(true)
                            .partial_filter_expression(doc! {"nativeBackgroundGroup":true})
                            .build(),
                    )
                    .build(),
            ])
            .await
            .map_err(storage_error("indexes.activity_groups"))?;
        self.db
            .collection::<Document>("scheduledJobs")
            .create_indexes([
                IndexModel::builder()
                    .keys(doc! {"grainId":1, "_id":1})
                    .build(),
                IndexModel::builder()
                    .keys(doc! {"rustClaimableAt":1})
                    .options(
                        IndexOptions::builder()
                            .name("rust_scheduled_claimable".to_owned())
                            .sparse(true)
                            .build(),
                    )
                    .build(),
            ])
            .await
            .map_err(storage_error("indexes.scheduled_due"))?;
        let indexes = [
            ("rust_backup_expiry", doc! {"expires":1}),
            (
                "rust_backup_account_expiry",
                doc! {"accountId":1,"expires":1},
            ),
            ("rust_backup_state_id", doc! {"state":1,"_id":1}),
            ("rust_backup_state_expiry", doc! {"state":1,"expires":1}),
            ("rust_backup_account_state", doc! {"accountId":1,"state":1}),
        ]
        .into_iter()
        .map(|(name, keys)| {
            IndexModel::builder()
                .keys(keys)
                .options(IndexOptions::builder().name(name.to_owned()).build())
                .build()
        })
        .collect::<Vec<_>>();
        self.db
            .collection::<Document>("rustShellBackups")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"expires":1,"_id":1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(cleanup_deadlines::live_backup_states())
                            .build(),
                    )
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.backup_deadlines"))?;
        for (collection, field) in [
            ("rustShellPendingPowerboxResults", "checkAt"),
            ("rustShellPendingWakeAcquires", "deadline"),
        ] {
            self.db
                .collection::<Document>(collection)
                .create_index(IndexModel::builder().keys(doc! {(field):1,"_id":1}).build())
                .await
                .map_err(storage_error("indexes.cleanup_deadlines"))?;
        }
        // These are ordinary indexes, never TTL: cleanup obligations must survive
        // expiry until the backend acknowledges filesystem deletion.
        self.db
            .collection::<records::BackupRecord>("rustShellBackups")
            .create_indexes(indexes)
            .await
            .map_err(storage_error("indexes.backups"))?;
        // Existing credentials acquire this binding only after native verification.
        // Unbound provider records are deliberately outside the unique index.
        self.db.collection::<Document>("users").create_index(IndexModel::builder()
            .keys(doc! {"services.oidc.issuer":1,"services.oidc.subject":1})
            .options(IndexOptions::builder().name("rust_oidc_identity".to_owned()).unique(true)
                .partial_filter_expression(doc! {"type":"credential","services.oidc.issuer":{"$type":"string"},"services.oidc.subject":{"$type":"string"}}).build())
            .build()).await.map_err(storage_error("indexes.oidc_identity"))?;
        Ok(())
    }

    async fn find(&self, collection: &str, query: Document) -> Result<Option<Document>, Error> {
        self.db
            .collection::<Document>(collection)
            .find_one(query)
            .await
            .map_err(storage_error("mod.find"))
    }
    async fn aggregate(
        &self,
        collection: &str,
        stages: Vec<Document>,
    ) -> Result<Vec<Document>, Error> {
        self.db
            .collection::<Document>(collection)
            .aggregate(stages)
            .await
            .map_err(storage_error("mod.aggregate"))?
            .try_collect()
            .await
            .map_err(storage_error("mod.aggregate"))
    }

    pub async fn session(&self, token: &str) -> Result<SessionInfo, Error> {
        self.session_by_key(&hash(token)).await
    }
    pub(crate) async fn session_by_key(&self, key: &str) -> Result<SessionInfo, Error> {
        let account = self.authorize_key(key).await?;
        Ok(SessionInfo {
            account: AccountInfo {
                name: account.name,
                key: hash(&account.account_id),
                picture_url: account.picture,
            },
            expires: account.expires,
        })
    }

    pub async fn list_apps(&self, token: &str, page: u32, app_id: &str) -> Result<AppList, Error> {
        let account = self.authorize(token).await?;
        let apps = self.apps(&account.account_id, Some(page), app_id).await?;
        self.authorize(token).await?;
        Ok(apps)
    }
}
