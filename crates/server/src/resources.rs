use crate::{grain::Scope, session::Session, shell_capnp as api};
use std::rc::Rc;

pub struct Action {
    pub session: Session,
    pub key: String,
}
impl api::app_action_handle::Server for Action {
    async fn create(
        self: Rc<Self>,
        params: api::app_action_handle::CreateParams,
        mut results: api::app_action_handle::CreateResults,
    ) -> capnp::Result<()> {
        let title = params.get()?.get_title()?.to_str()?.trim().to_owned();
        let session = self.session.clone();
        let action = self.key.clone();
        // A browser disconnect cannot interrupt an issued first start or its
        // publication/cleanup decision. Never retry the backend mutation.
        let result =
            tokio::task::spawn_local(async move { create(&session, &action, &title).await })
                .await
                .unwrap_or_else(|_| Err(crate::backend::uncertain().into()));
        let grain_id = match result {
            Ok(id) => id,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        results
            .get()
            .init_result()
            .init_value()
            .set_grain_id(grain_id);
        Ok(())
    }
}

async fn create(
    session: &Session,
    action: &str,
    title: &str,
) -> Result<String, crate::application_error::Error> {
    use crate::{
        backend,
        repository::{Error, Repository},
    };
    use axum::http::StatusCode;
    if title.is_empty() {
        return Err(Error::Invalid("Enter a grain title.").into());
    }
    let Some(repo) = &session.repository else {
        let value = session
            .call(
                "createGrain",
                serde_json::json!({"actionId":action,"title":title}),
            )
            .await?;
        return value["grainId"]
            .as_str()
            .map(str::to_owned)
            .ok_or((StatusCode::BAD_GATEWAY, "Missing created grain ID".into()));
    };
    let backend = session.backend.as_ref().ok_or_else(backend::unavailable)?;
    let policy_error = |e| match e {
        Error::RestoreInvitationRequired => (
            StatusCode::FORBIDDEN,
            "Only invited users or demo users can create grains.".into(),
        ),
        Error::RestoreQuotaExceeded => (
            StatusCode::PAYMENT_REQUIRED,
            "You are out of space. Delete some grains and try again.".into(),
        ),
        Error::GrainUnavailable => (
            StatusCode::NOT_FOUND,
            "This app action is no longer installed for your account.".into(),
        ),
        other => crate::application_error::Error::from(other),
    };
    let refresh_quota = async || -> Result<(), crate::application_error::Error> {
        if repo
            .restore_needs_ldap_refresh(&session.token)
            .await
            .map_err(policy_error)?
        {
            repo.refresh_directory_quota(&session.token).await?;
        }
        Ok(())
    };
    refresh_quota().await?;
    let grain = Repository::new_grain_id()?;
    let mut hold = backend
        .try_hold_creation(&grain)
        .await?
        .ok_or(Error::Unavailable)?;
    let plan = repo
        .reserve_grain_creation(&session.token, action, &grain)
        .await
        .map_err(policy_error)?;
    let result = async {
        hold.first_start(&plan.start).await?;
        refresh_quota().await?;
        repo.publish_grain_creation(&session.token, action, title, &plan)
            .await
            .map_err(policy_error)?;
        Ok(grain.clone())
    }
    .await;
    if result.is_err() {
        // On an uncertain commit, this only touches an extant reservation.
        // A published grain can never be queued by this path.
        if let Err(error) = repo.abandon_grain_creation(&grain, &plan.start.owner).await {
            eprintln!("Rust shell grain creation cleanup: {error}");
        }
    }
    result
}

pub struct ViewReference {
    pub scope: Rc<Scope>,
    pub grain_id: String,
}
impl api::view_reference::Server for ViewReference {
    async fn open(
        self: Rc<Self>,
        params: api::view_reference::OpenParams,
        mut results: api::view_reference::OpenResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let resume = input
            .has_resume()
            .then(|| crate::repository::Resume::read(input.get_resume()?))
            .transpose()?;
        let key = resume.as_ref().map(|r| r.key.clone());
        let (view, session) = match self.scope.open(self.grain_id.clone(), resume).await {
            Ok(opened) => opened,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let mut out = results.get().init_result().init_value();
        out.set_session(session);
        if let Some(key) = key.filter(|_| self.scope.supports_resume()) {
            out.set_resume_key(key);
        }
        let mut out = out.init_view();
        out.set_grain_id(&view.grain_id);
        out.set_origin(&view.origin);
        out.set_url(&view.url);
        out.set_title(&view.title);
        out.set_owner_title(&view.owner_title);
        out.set_icon_src(&view.icon_src);
        out.set_pin_icon_src(&view.pin_icon_src);
        out.set_main_href(&view.main_href);
        out.set_owned(view.owned);
        out.set_backup_warning(&view.backup_warning);
        Ok(())
    }
}

pub struct GrainHandle {
    pub session: Session,
    pub grain_id: String,
}
impl api::grain_handle::Server for GrainHandle {
    async fn acknowledge_activity(
        self: Rc<Self>,
        params: api::grain_handle::AcknowledgeActivityParams,
        mut results: api::grain_handle::AcknowledgeActivityResults,
    ) -> capnp::Result<()> {
        let lease = params.get()?.get_lease()?.to_str()?;
        let binding = crate::repository::ViewOfferLease::Account {
            login: &self.session.token,
        };
        let outcome = async {
            self.session
                .repository
                .as_ref()
                .ok_or(crate::repository::Error::Unavailable)?
                .acknowledge_grain_activity(lease, binding, Some(&self.grain_id))
                .await
        }
        .await;
        let result = results.get().init_result();
        match outcome {
            Ok(()) => {
                result.init_value();
                Ok(())
            }
            Err(error) => crate::workflow::failure(error.into(), result.init_failure()),
        }
    }

    async fn list_scheduled_tasks(
        self: Rc<Self>,
        params: api::grain_handle::ListScheduledTasksParams,
        mut results: api::grain_handle::ListScheduledTasksResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after()?.to_str()?;
        let result = match &self.session.repository {
            Some(repo) => {
                repo.scheduled_tasks(&self.session.token, &self.grain_id, after)
                    .await
            }
            None => Err(crate::repository::Error::Unavailable),
        };
        write_task_page(result, results.get().init_result())
    }
    async fn read(
        self: Rc<Self>,
        _: api::grain_handle::ReadParams,
        mut results: api::grain_handle::ReadResults,
    ) -> capnp::Result<()> {
        match self.session.grain_state(&self.grain_id).await {
            Ok(value) => {
                let state = match value {
                    crate::read_model::GrainState::Active => api::GrainDisposition::Active,
                    crate::read_model::GrainState::Trashed => api::GrainDisposition::Trashed,
                    crate::read_model::GrainState::OwnerTrashed => {
                        api::GrainDisposition::OwnerTrashed
                    }
                    crate::read_model::GrainState::Unavailable => {
                        api::GrainDisposition::Unavailable
                    }
                };
                results
                    .get()
                    .init_result()
                    .init_value()
                    .set_disposition(state);
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn trash(
        self: Rc<Self>,
        _: api::grain_handle::TrashParams,
        mut results: api::grain_handle::TrashResults,
    ) -> capnp::Result<()> {
        match self.session.trash_grain(&self.grain_id).await {
            Ok(_) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn restore(
        self: Rc<Self>,
        _: api::grain_handle::RestoreParams,
        mut results: api::grain_handle::RestoreResults,
    ) -> capnp::Result<()> {
        match self.session.restore_grain(&self.grain_id).await {
            Ok(_) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn remove(
        self: Rc<Self>,
        _: api::grain_handle::RemoveParams,
        mut results: api::grain_handle::RemoveResults,
    ) -> capnp::Result<()> {
        match self.session.remove_grain(&self.grain_id).await {
            Ok(_) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn restart(
        self: Rc<Self>,
        _: api::grain_handle::RestartParams,
        mut results: api::grain_handle::RestartResults,
    ) -> capnp::Result<()> {
        match self.session.restart_grain(&self.grain_id).await {
            Ok(_) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn clone_grain(
        self: Rc<Self>,
        _: api::grain_handle::CloneGrainParams,
        mut results: api::grain_handle::CloneGrainResults,
    ) -> capnp::Result<()> {
        let copy = crate::restore::restore(
            self.session.clone(),
            crate::restore::RestoreSource::Clone(self.grain_id.clone()),
        );
        match tokio::task::spawn_local(copy)
            .await
            .unwrap_or_else(|_| Err(crate::backend::uncertain().into()))
        {
            Ok(id) => {
                results.get().init_result().init_value().set_grain_id(id);
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
    async fn prepare_backup(
        self: Rc<Self>,
        _: api::grain_handle::PrepareBackupParams,
        mut results: api::grain_handle::PrepareBackupResults,
    ) -> capnp::Result<()> {
        match self.session.prepare_backup(&self.grain_id).await {
            Ok(id) => {
                results
                    .get()
                    .init_result()
                    .init_value()
                    .set_url(format!("/download-backup/{id}"));
                Ok(())
            }
            Err(error) => {
                crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        }
    }
}

pub(crate) fn write_task_page(
    result: Result<crate::repository::TaskPage, crate::repository::Error>,
    out: api::result::Builder<'_, api::scheduled_task_page::Owned>,
) -> capnp::Result<()> {
    let page = match result {
        Ok(page) => page,
        Err(error) => return crate::workflow::failure(error.into(), out.init_failure()),
    };
    let mut output = out.init_value();
    output.set_next_cursor(page.next_cursor);
    let mut rows = output.init_tasks(page.tasks.len() as u32);
    for (index, task) in page.tasks.into_iter().enumerate() {
        let mut row = rows.reborrow().get(index as u32);
        row.set_grain_id(task.grain_id);
        row.set_description(task.description);
        row.set_period(task.period);
        row.set_next(task.next);
        row.set_created(task.created);
        row.set_stopped(task.stopped);
    }
    Ok(())
}
