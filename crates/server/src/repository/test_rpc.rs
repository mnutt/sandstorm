//! Public shell RPCs against a disposable replica set, without a browser or Meteor.
use super::{test_replica, Repository};
use crate::{
    oauth::{Provider, Service},
    session::Session,
    shell_capnp::{grain_handle, result, shell, FailureCode},
};
use std::{rc::Rc, sync::Arc, time::Duration};

pub(super) struct Account {
    pub id: String,
    pub shell: shell::Client,
}

impl Account {
    pub(super) fn grain(&self, id: &str) -> grain_handle::Client {
        let mut request = self.shell.grain_request();
        request.get().set_grain_id(id);
        request.send().pipeline.get_handle()
    }
}

pub(super) async fn run(test: impl AsyncFnOnce(Arc<Repository>) -> capnp::Result<()>) {
    let (_dir, _mongo, repo) = test_replica::fixture().await;
    tokio::task::LocalSet::new()
        .run_until(tokio::time::timeout(Duration::from_secs(30), test(repo)))
        .await
        .expect("shell RPC test timed out")
        .unwrap();
}

pub(super) async fn login(repo: &Arc<Repository>, name: &str) -> Account {
    let token = repo
        .login_with_dev_account(name, true, None)
        .await
        .unwrap()
        .token;
    let id = repo.authorize(&token).await.unwrap().account_id;
    let origin = "https://example.org";
    let shell = client(Session {
        github: Service::new(origin, Provider::Github),
        google: Service::new(origin, Provider::Google),
        oidc: Service::new(origin, Provider::Oidc),
        origin: origin.into(),
        bridge: None,
        token,
        repository: Some(repo.clone()),
        backend: None,
        file_jobs: Default::default(),
    });
    Account { id, shell }
}

pub(super) fn client(session: Session) -> shell::Client {
    let link = Rc::new(crate::interop::Link::new(None));
    capnp_rpc::new_client(crate::service::Shell::new(link, Some(session), None).unwrap())
}

// Malformed or unset responses must never satisfy an expected application failure.
pub(super) fn outcome<T: capnp::traits::Owned>(
    response: result::Reader<'_, T>,
) -> Result<T::Reader<'_>, FailureCode> {
    match response.which().unwrap() {
        result::Value(value) => Ok(value.unwrap()),
        result::Failure(error) => Err(error.unwrap().get_code().unwrap()),
        result::Unset(()) => panic!("missing RPC result"),
    }
}
