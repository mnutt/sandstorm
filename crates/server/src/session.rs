//! Authenticated requests use the installed repository. Browser tests can supply
//! a fixture over a private socket when no database is configured.
use crate::{
    application_error::Error,
    bridge::Bridge,
    read_model::{
        AppList, Entry, Grain, GrainQuery, Pages, Profile, ProfileEdit, SessionInfo, Snapshot,
    },
    repository::Repository,
};
use axum::http::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone)]
pub struct Session {
    pub github: crate::oauth::Service,
    pub google: crate::oauth::Service,
    pub oidc: crate::oauth::Service,
    pub origin: String,
    pub file_jobs: std::sync::Arc<crate::file_jobs::FileJobs>,
    pub backend: Option<crate::backend::Backend>,
    pub bridge: Option<Bridge>,
    pub token: String,
    pub repository: Option<Arc<Repository>>,
}

pub(crate) enum ShellWatch<'a> {
    Mongo {
        repo: &'a Repository,
        token: &'a str,
        cursor: crate::repository::ProjectionWatch,
    },
    Bridge {
        session: &'a Session,
        version: String,
    },
}

pub(crate) enum RootWatch<'a> {
    Summary {
        repo: &'a Repository,
        token: &'a str,
        cursor: Box<crate::repository::RootWatch>,
    },
    Bridge(&'a Session),
}

impl RootWatch<'_> {
    pub(crate) async fn snapshot(&mut self, after: Option<&str>) -> Result<Snapshot, Error> {
        match self {
            Self::Summary {
                repo,
                token,
                cursor,
            } => Ok(cursor.root_snapshot(repo, token, after).await?),
            Self::Bridge(session) => match after {
                Some(version) => session.bridge_watch(version, Pages::default(), None).await,
                None => session.read("snapshot", json!({})).await,
            },
        }
    }
}

impl ShellWatch<'_> {
    pub(crate) async fn grains(
        &mut self,
        page: u32,
        query: &GrainQuery,
    ) -> Result<(Vec<Grain>, bool), Error> {
        match self {
            Self::Mongo {
                repo,
                token,
                cursor,
            } => Ok(cursor.grains(repo, token, page, query).await?),
            Self::Bridge { session, version } => {
                let snapshot = session
                    .bridge_watch(
                        version,
                        Pages {
                            grains: page,
                            ..Default::default()
                        },
                        Some(query),
                    )
                    .await?;
                *version = snapshot.version;
                Ok((snapshot.grains, snapshot.grains_limited))
            }
        }
    }

    pub(crate) async fn delivery_summary(
        &mut self,
        grain: &str,
        desktop: bool,
    ) -> Result<(u32, Vec<String>), Error> {
        match self {
            Self::Mongo {
                repo,
                token,
                cursor,
            } => Ok(cursor.delivery_summary(repo, token, grain, desktop).await?),
            Self::Bridge { .. } => Err(crate::repository::Error::Unavailable.into()),
        }
    }
    pub(crate) async fn notifications(
        &mut self,
        page: u32,
        unread_only: bool,
        grain: &str,
        language: &str,
    ) -> Result<(Vec<Entry>, u32), Error> {
        match self {
            Self::Mongo {
                repo,
                token,
                cursor,
            } => Ok(cursor
                .notifications(repo, token, page, unread_only, grain, language)
                .await?),
            Self::Bridge { session, version } => {
                let snapshot = session
                    .bridge_watch(
                        version,
                        Pages {
                            notifications: page,
                            unread_only,
                            ..Default::default()
                        },
                        None,
                    )
                    .await?;
                *version = snapshot.version;
                Ok((snapshot.entries, snapshot.total))
            }
        }
    }
}

impl Session {
    pub fn test_bridge(&self) -> Result<&Bridge, Error> {
        self.bridge.as_ref().ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "This operation is unavailable.".into(),
            )
        })
    }

    pub async fn call(&self, action: &str, mut input: Value) -> Result<Value, Error> {
        input["token"] = json!(self.token);
        self.test_bridge()?.call(action, input).await
    }
    async fn read<T: DeserializeOwned>(&self, action: &str, input: Value) -> Result<T, Error> {
        serde_json::from_value(self.call(action, input).await?)
            .map_err(|_| (StatusCode::BAD_GATEWAY, "Invalid fixture response.".into()))
    }
    pub async fn account_settings(&self) -> Result<crate::read_model::AccountSettings, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.account_settings(&self.token).await?),
            None => {
                self.read("accountSettings", json!({"operation":"state","data":{}}))
                    .await
            }
        }
    }
    pub async fn set_primary_email(
        &self,
        email: &str,
    ) -> Result<crate::read_model::AccountSettings, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.set_primary_email(&self.token, email).await?),
            None => {
                self.read(
                    "accountSettings",
                    json!({"operation":"primary","data":{"email":email}}),
                )
                .await
            }
        }
    }
    pub async fn change_credential(
        &self,
        id: &str,
        change: crate::domain::CredentialChange,
    ) -> Result<crate::read_model::AccountSettings, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.change_credential(&self.token, id, change).await?),
            None => {
                let (operation, data) = match change {
                    crate::domain::CredentialChange::Unlink => ("unlink", json!({"id":id})),
                    crate::domain::CredentialChange::SetLoginAllowed(allowed) => {
                        ("allowLogin", json!({"id":id,"allowLogin":allowed}))
                    }
                };
                self.read(
                    "accountSettings",
                    json!({"operation":operation,"data":data}),
                )
                .await
            }
        }
    }
    pub async fn send_verification_email(
        &self,
        email: &str,
        allow_login: bool,
    ) -> Result<crate::read_model::AccountSettings, Error> {
        if self.repository.is_none() {
            return self.read("accountSettings",json!({"operation":"sendEmail","data":{"email":email,"allowLogin":allow_login}})).await;
        }
        // Finish the issued send and its cleanup even if the browser disconnects.
        let session = self.clone();
        let email = email.to_owned();
        tokio::task::spawn_local(async move {
            crate::mail::send_verification(&session, &email, allow_login).await
        })
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not confirm email delivery. It was not retried.".into(),
            )
        })?
    }
    pub async fn verify_email_credential(
        &self,
        email: &str,
        code: &str,
        allow_login: bool,
    ) -> Result<crate::read_model::AccountSettings, Error> {
        match &self.repository {
            Some(repo)=>Ok(repo.verify_email_credential(&self.token,email,code,allow_login).await?),
            None=>self.read("accountSettings",json!({"operation":"verifyEmail","data":{"email":email,"code":code,"allowLogin":allow_login}})).await,
        }
    }
    pub async fn poll_account_link(
        &self,
        provider: Option<crate::oauth::Provider>,
        request: &str,
    ) -> Result<Option<crate::read_model::AccountSettings>, Error> {
        use crate::{oauth::Completion, repository::ProviderIdentity};
        let Some(repo) = &self.repository else {
            let (operation, data) = match provider {
                Some(provider) => (
                    "oauthFinish",
                    json!({"provider":provider.name(),"request":request}),
                ),
                None => ("samlFinish", json!({"request":request})),
            };
            let value = self.account_operation(operation, data).await?;
            if value["authorization"]["pending"] == true {
                return Ok(None);
            }
            return serde_json::from_value(value).map(Some).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Invalid account authorization response.".into(),
                )
            });
        };
        self.info().await?;
        let binding = format!("link:{}", self.token);
        let oauth;
        let saml;
        let identity = if let Some(provider) = provider {
            let Completion::Verified(identity) = self
                .oauth_service(provider)
                .finish(repo, &binding, request)
                .await?
            else {
                return Ok(None);
            };
            oauth = identity;
            ProviderIdentity::OAuth(&oauth)
        } else {
            let Some(identity) = repo.finish_saml(&binding, request).await? else {
                return Ok(None);
            };
            saml = identity;
            ProviderIdentity::Saml(&saml)
        };
        Ok(Some(
            repo.link_provider_credential(&self.token, identity).await?,
        ))
    }

    fn oauth_service(&self, provider: crate::oauth::Provider) -> &crate::oauth::Service {
        use crate::oauth::Provider;
        match provider {
            Provider::Github => &self.github,
            Provider::Google => &self.google,
            Provider::Oidc => &self.oidc,
        }
    }
    pub async fn authorize_account(
        &self,
        provider: crate::oauth::Provider,
        action: crate::oauth::Action<'_>,
    ) -> Result<crate::oauth::AccountAuthorization, Error> {
        use crate::oauth::{AccountAuthorization, Action, Authorization, Completion};
        let repo = self.repository.as_ref().ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Account storage unavailable.".into(),
        ))?;
        self.info().await?;
        let service = self.oauth_service(provider);
        let binding = format!("link:{}", self.token);
        let authorization = match action {
            Action::Start => Some(service.start(repo, &binding).await?),
            Action::Cancel(request) => {
                service.cancel(&binding, request);
                None
            }
            Action::Finish(request) => match service.finish(repo, &binding, request).await? {
                Completion::Pending => Some(Authorization {
                    request: request.into(),
                    pending: true,
                    ..Default::default()
                }),
                Completion::Verified(identity) => {
                    return Ok(AccountAuthorization {
                        settings: repo
                            .link_provider_credential(
                                &self.token,
                                crate::repository::ProviderIdentity::OAuth(&identity),
                            )
                            .await?,
                        authorization: None,
                    })
                }
            },
        };
        Ok(AccountAuthorization {
            settings: self.account_settings().await?,
            authorization,
        })
    }

    pub async fn account_operation(&self, operation: &str, data: Value) -> Result<Value, Error> {
        if let Some(repo) = &self.repository {
            let mut state = json!(repo.account_settings(&self.token).await?);
            let binding = format!("link:{}", self.token);
            match operation {
                "samlStart" => {
                    state["authorization"] = json!(repo.start_saml(&binding, &self.origin).await?)
                }
                "samlFinish" | "samlCancel" => {
                    let key = data["request"]
                        .as_str()
                        .ok_or((StatusCode::BAD_REQUEST, "Missing SAML request.".into()))?;
                    if operation == "samlCancel" {
                        repo.cancel_saml(&binding, key).await?;
                    } else if let Some(identity) = repo.finish_saml(&binding, key).await? {
                        return Ok(json!(
                            repo.link_provider_credential(
                                &self.token,
                                crate::repository::ProviderIdentity::Saml(&identity)
                            )
                            .await?
                        ));
                    } else {
                        state["authorization"] = json!({"request":key,"pending":true});
                    }
                }
                _ => return Err((StatusCode::BAD_REQUEST, "Unknown account operation.".into())),
            }
            return Ok(state);
        }
        let result = self
            .call(
                "accountSettings",
                json!({"operation":operation,"data":data}),
            )
            .await?;
        Ok(result)
    }
    pub async fn info(&self) -> Result<SessionInfo, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.session(&self.token).await?),
            None => self.read("session", json!({})).await,
        }
    }
    pub async fn grain_state(&self, id: &str) -> Result<crate::read_model::GrainState, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.grain_state(&self.token, id).await?),
            None => self
                .read::<crate::read_model::GrainStatus>(
                    "manageGrain",
                    json!({"grainId":id,"operation":"read"}),
                )
                .await
                .map(|value| value.state),
        }
    }
    pub async fn change_grain_versions(&self, id: &str, downgrade: bool) -> Result<(), Error> {
        let repo = self
            .repository
            .as_ref()
            .ok_or_else(crate::backend::unavailable)?;
        let backend = self
            .backend
            .as_ref()
            .ok_or_else(crate::backend::unavailable)?;
        drop(backend.connect().await?);
        if downgrade {
            repo.downgrade_grains(&self.token, id).await?;
        } else {
            repo.upgrade_installation(&self.token, id).await?;
        }
        Ok(())
    }
    pub async fn restart_grain(&self, id: &str) -> Result<(), Error> {
        let Some(repo) = &self.repository else {
            return self
                .call("manageGrain", json!({"grainId":id,"operation":"restart"}))
                .await
                .map(|_| ());
        };
        let owner = repo.grain_owner_for_restart(&self.token, id).await?;
        let backend = self
            .backend
            .as_ref()
            .ok_or_else(crate::backend::unavailable)?;
        let connection = backend.connect().await?;
        // Recheck after connecting, immediately before issuing the command.
        repo.grain_owner_for_restart(&self.token, id).await?;
        connection.shutdown_grain(&owner, id).await?;
        // The effect has happened; a subsequent revocation is an uncertain outcome
        // for this caller, never permission to replay the command.
        repo.grain_owner_for_restart(&self.token, id)
            .await
            .map_err(|_| crate::backend::uncertain())?;
        Ok(())
    }
    pub async fn trash_grain(&self, id: &str) -> Result<(), Error> {
        let Some(repo) = &self.repository else {
            return self
                .call("manageGrain", json!({"grainId":id,"operation":"trash"}))
                .await
                .map(|_| ());
        };
        Ok(repo.trash_grain(&self.token, id).await?)
    }
    pub async fn remove_grain(&self, id: &str) -> Result<(), Error> {
        let Some(repo) = &self.repository else {
            return self
                .call("manageGrain", json!({"grainId":id,"operation":"remove"}))
                .await
                .map(|_| ());
        };
        if let Some(job) = repo.remove_grain(&self.token, id).await? {
            let backend = self
                .backend
                .as_ref()
                .ok_or_else(crate::backend::uncertain)?;
            crate::cleanup::delete_grain(repo, backend, &job).await?;
        }
        Ok(())
    }
    pub async fn prepare_backup(&self, id: &str) -> Result<String, Error> {
        let Some(repo) = &self.repository else {
            let value = self
                .call("manageGrain", json!({"grainId":id,"operation":"backup"}))
                .await?;
            return value["id"]
                .as_str()
                .filter(|id| crate::backup::valid_id(id))
                .map(str::to_owned)
                .ok_or_else(crate::backend::uncertain)
                .map_err(Into::into);
        };
        let backend = self
            .backend
            .clone()
            .ok_or_else(crate::backend::unavailable)?;
        let plan = std::rc::Rc::new(repo.prepare_backup(&self.token, id).await?);
        let guard = self.file_jobs.lock(&plan.id).await;
        let repo = repo.clone();
        let token = self.token.clone();
        // Once dispatch is possible, the browser can disconnect without releasing
        // the cleanup lock while the archive is still being written.
        tokio::task::spawn_local(async move {
            let _guard = guard;
            let outcome = async {
                let connection = backend.connect().await?;
                crate::backup::create_backup(connection, plan.clone(), repo.clone(), token.clone())
                    .await?;
                repo.ready_backup(&token, &plan).await?;
                Ok(plan.id.clone())
            }
            .await;
            if outcome.is_err() {
                if let Err(error) = repo.abandon_backup(&plan.id).await {
                    eprintln!("Rust shell backup cleanup: {error}");
                }
            }
            outcome
        })
        .await
        .unwrap_or_else(|_| Err(crate::backend::uncertain().into()))
    }
    pub async fn backup_download(&self, id: &str, consume: bool) -> Result<String, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.backup_download(&self.token, id, consume).await?),
            None => Ok(self
                .call("backupDownload", json!({"id":id,"consume":consume}))
                .await?["name"]
                .as_str()
                .unwrap_or("backup")
                .into()),
        }
    }
    pub async fn restore_grain(&self, id: &str) -> Result<(), Error> {
        match &self.repository {
            Some(repo) => Ok(repo.restore_grain(&self.token, id).await?),
            None => self
                .call("manageGrain", json!({"grainId":id,"operation":"restore"}))
                .await
                .map(|_| ()),
        }
    }
    pub async fn notification_details(
        &self,
        key: &str,
    ) -> Result<crate::read_model::NotificationDetails, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.notification_details(&self.token, key).await?),
            None => {
                self.read("notification", json!({"key":key,"operation":"details"}))
                    .await
            }
        }
    }
    pub async fn set_statistics_reporting(
        &self,
        key: &str,
        enabled: bool,
    ) -> Result<crate::read_model::Statistics, Error> {
        match &self.repository {
            Some(repo) => Ok(repo
                .set_statistics_reporting(&self.token, key, enabled)
                .await?),
            None => match self
                .read(
                    "notification",
                    json!({"key":key,"operation":"setStats","enabled":enabled}),
                )
                .await?
            {
                crate::read_model::NotificationDetails::Statistics { enabled, sample } => {
                    Ok(crate::read_model::Statistics { enabled, sample })
                }
                _ => Err((StatusCode::BAD_GATEWAY, "Invalid statistics result.".into())),
            },
        }
    }
    pub async fn mark_notification_read(&self, key: &str) -> Result<(), Error> {
        match &self.repository {
            Some(repo) => Ok(repo.mark_notification_read(&self.token, key).await?),
            None => self.call("read", json!({"key":key})).await.map(|_| ()),
        }
    }
    pub async fn mark_all_notifications_read(&self) -> Result<(), Error> {
        match &self.repository {
            Some(repo) => Ok(repo.mark_all_notifications_read(&self.token).await?),
            None => self.call("read", json!({})).await.map(|_| ()),
        }
    }
    pub async fn dismiss_notification(&self, key: &str) -> Result<(), Error> {
        if let Some(repo) = &self.repository {
            return Ok(repo.dismiss_notification(&self.token, key).await?);
        }
        self.call("dismiss", json!({"id":key})).await.map(|_| ())
    }
    pub async fn profile(&self) -> Result<Profile, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.profile(&self.token).await?),
            None => self.read("getProfile", json!({})).await,
        }
    }
    pub async fn update_profile(&self, edit: ProfileEdit) -> Result<Profile, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.update_profile(&self.token, edit).await?),
            None => {
                self.read(
                    "updateProfile",
                    json!({"profile":edit,"expectedVersion":edit.expected_version}),
                )
                .await
            }
        }
    }
    pub async fn picture_upload(&self) -> Result<String, Error> {
        if let Some(repo) = &self.repository {
            let info = repo.session(&self.token).await?;
            return Ok(format!("/profile-picture?account={}", info.account.key));
        }
        let value = self.call("uploadPicture", json!({})).await?;
        value["uploadUrl"]
            .as_str()
            .map(str::to_owned)
            .ok_or((StatusCode::BAD_GATEWAY, "Invalid upload URL".into()))
    }
    pub async fn install_catalog(&self) -> Result<crate::read_model::InstallCatalog, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.install_catalog(&self.token).await?),
            None => {
                self.read("install", json!({"operation":"catalog","data":{}}))
                    .await
            }
        }
    }
    pub async fn apps(&self, page: u32, app_id: &str) -> Result<AppList, Error> {
        match &self.repository {
            Some(repo) => Ok(repo.list_apps(&self.token, page, app_id).await?),
            None => {
                self.read("listApps", json!({"page":page,"appId":app_id}))
                    .await
            }
        }
    }
    pub async fn app_catalog(
        &self,
        page: u32,
        search: &str,
    ) -> Result<crate::read_model::AppCatalog, Error> {
        if let Some(repo) = &self.repository {
            return Ok(repo.app_catalog(&self.token, page, search).await?);
        }
        // The compatibility bridge pages by action. Group its pages before
        // applying the same search and ordering as the native catalog.
        let mut tiles = std::collections::HashMap::new();
        for chunk in 0.. {
            let list = self.apps(chunk, "").await?;
            for action in list.actions {
                let id = if action.app_id.is_empty() {
                    &action.key
                } else {
                    &action.app_id
                };
                tiles.entry(id.clone()).or_insert(action);
            }
            if !list.limited {
                break;
            }
        }
        let selection = crate::read_model::CatalogSelection::new(
            tiles
                .iter()
                .map(|(id, app)| crate::read_model::AppSummary {
                    id: id.clone(),
                    title: app.app_title.clone(),
                    grain_count: app.grain_count,
                    development: app.development,
                })
                .collect(),
            page,
            search,
        );
        Ok(selection.populate(tiles))
    }
    pub(crate) fn root_watch(&self) -> RootWatch<'_> {
        match &self.repository {
            Some(repo) => RootWatch::Summary {
                repo,
                token: &self.token,
                cursor: Box::new(repo.root_watch()),
            },
            None => RootWatch::Bridge(self),
        }
    }

    async fn bridge_watch(
        &self,
        version: &str,
        pages: Pages,
        query: Option<&GrainQuery>,
    ) -> Result<Snapshot, Error> {
        let mut input = json!({"after":version,"pages":pages});
        if let Some(query) = query {
            input["query"] = json!(query);
        }
        self.read("watch", input).await
    }

    fn projection_watch(
        &self,
        subscribe: fn(&Repository) -> crate::repository::ProjectionWatch,
    ) -> ShellWatch<'_> {
        match &self.repository {
            Some(repo) => ShellWatch::Mongo {
                repo,
                token: &self.token,
                cursor: subscribe(repo),
            },
            None => ShellWatch::Bridge {
                session: self,
                version: "0".repeat(64),
            },
        }
    }

    pub(crate) fn grain_list_watch(&self) -> ShellWatch<'_> {
        self.projection_watch(Repository::grain_list_watch)
    }
    pub(crate) fn notification_list_watch(&self) -> ShellWatch<'_> {
        self.projection_watch(Repository::notification_list_watch)
    }

    pub async fn logout(&self) -> Result<Value, Error> {
        let Some(repo) = &self.repository else {
            return self.call("logout", json!({})).await;
        };
        let destination = repo.saml_logout_destination(&self.token).await;
        repo.revoke(&self.token).await?;
        if self.bridge.is_some() {
            let _ = self.call("revokeGrainLeases", json!({})).await;
        }
        Ok(match destination {
            Ok(Some(url)) => json!({"redirectUrl":url}),
            Ok(None) | Err(crate::repository::Error::Unauthorized) => json!({}),
            Err(_) => {
                json!({"warning":"Signed out of Sandstorm, but identity-provider logout could not start."})
            }
        })
    }
}
