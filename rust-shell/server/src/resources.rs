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
        let session = &self.session;
        let input = params.get()?;
        let action = &self.key;
        let title = input.get_title()?.to_str()?;
        let value = match session
            .call(
                "createGrain",
                serde_json::json!({"actionId":action,"title":title}),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let grain_id = value["grainId"]
            .as_str()
            .ok_or_else(|| capnp::Error::failed("Missing created grain ID".into()))?;
        results
            .get()
            .init_result()
            .init_value()
            .set_grain_id(grain_id);
        Ok(())
    }
}

pub struct ViewReference {
    pub scope: Rc<Scope>,
    pub grain_id: String,
}
impl api::view_reference::Server for ViewReference {
    async fn open(
        self: Rc<Self>,
        _: api::view_reference::OpenParams,
        mut results: api::view_reference::OpenResults,
    ) -> capnp::Result<()> {
        let (view, session) = match self.scope.open(self.grain_id.clone()).await {
            Ok(opened) => opened,
            Err(error) => {
                return crate::workflow::failure(error, results.get().init_result().init_failure())
            }
        };
        let mut out = results.get().init_result().init_value();
        out.set_session(session);
        let mut out = out.init_view();
        out.set_grain_id(&view.grain_id);
        out.set_origin(&view.origin);
        out.set_url(&view.url);
        out.set_title(&view.title);
        out.set_owner_title(&view.owner_title);
        out.set_icon_src(&view.icon_src);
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
impl GrainHandle {
    async fn change(&self, operation: &str) -> Result<serde_json::Value, crate::bridge::Error> {
        self.session
            .call(
                "manageGrain",
                serde_json::json!({"grainId":self.grain_id,"operation":operation}),
            )
            .await
    }
}
impl api::grain_handle::Server for GrainHandle {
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
    async fn prepare_backup(
        self: Rc<Self>,
        _: api::grain_handle::PrepareBackupParams,
        mut results: api::grain_handle::PrepareBackupResults,
    ) -> capnp::Result<()> {
        match self.change("backup").await {
            Ok(value) => {
                let id = value["id"]
                    .as_str()
                    .filter(|id| crate::backup::valid_id(id))
                    .ok_or_else(|| capnp::Error::failed("Invalid backup ID".into()))?;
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
