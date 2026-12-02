//! A second shell may clean up an expired backup independently of the local file lock.
use super::{backend, write_backup_info, Connection};
use crate::{
    application_error::Error,
    domain::BackupPlan,
    repository::{self, Repository},
};
use std::{cell::Cell, rc::Rc, sync::Arc};

struct Admission {
    plan: Rc<BackupPlan>,
    repo: Arc<Repository>,
    token: String,
    outcome: Cell<Option<Result<(), repository::Error>>>,
}

impl backend::backup_admission::Server for Admission {
    async fn admit(
        self: Rc<Self>,
        _: backend::backup_admission::AdmitParams,
        _: backend::backup_admission::AdmitResults,
    ) -> capnp::Result<()> {
        let result = self.repo.admit_backup(&self.token, &self.plan).await;
        let reply = result
            .as_ref()
            .map(|_| ())
            .map_err(|err| capnp::Error::failed(err.to_string()));
        self.outcome.set(Some(result));
        reply
    }
}

impl Connection {
    pub(crate) async fn create_backup(
        mut self,
        plan: Rc<BackupPlan>,
        repo: Arc<Repository>,
        token: String,
    ) -> Result<(), Error> {
        // The checked method registers this ID with deleteBackup before calling admit.
        // Older backends must reject the request before they start writing an archive.
        let mut request = self.client.backup_grain_checked_request();
        request.get().set_backup_id(&plan.id);
        request.get().set_owner_id(&plan.owner_id);
        request.get().set_grain_id(&plan.grain_id);
        write_backup_info(&plan.info, request.get().init_info())?;
        let admission = Rc::new(Admission {
            plan,
            repo,
            token,
            outcome: Cell::new(None),
        });
        request
            .get()
            .set_admission(capnp_rpc::new_client_from_rc(admission.clone()));
        let result = self.run("create backup", request.send().promise).await;
        match admission.outcome.take() {
            Some(Err(error)) => Err(error.into()),
            Some(Ok(())) => result.map(|_| ()).map_err(Into::into),
            None => Err(result.err().unwrap_or_else(super::uncertain).into()),
        }
    }
}
