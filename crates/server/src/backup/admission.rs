//! A second shell may clean up an expired backup independently of the local file lock.
use crate::{
    application_error::Error,
    domain::BackupPlan,
    repository::{self, Repository},
};
use crate::{backend::Connection, sandstorm_capnp::backend_capnp::backend};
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

pub(crate) async fn create_backup(
    connection: Connection,
    plan: Rc<BackupPlan>,
    repo: Arc<Repository>,
    token: String,
) -> Result<(), Error> {
    let admission = Rc::new(Admission {
        plan: plan.clone(),
        repo,
        token,
        outcome: Cell::new(None),
    });
    let result = connection
        .create_backup(&plan, capnp_rpc::new_client_from_rc(admission.clone()))
        .await;
    match admission.outcome.take() {
        Some(Err(error)) => Err(error.into()),
        Some(Ok(())) => result.map_err(Into::into),
        None => Err(result
            .err()
            .unwrap_or_else(crate::backend::uncertain)
            .into()),
    }
}
