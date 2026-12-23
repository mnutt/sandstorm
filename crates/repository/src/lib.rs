//! MongoDB persistence, account providers and shared application contracts.
// Tests access private fixtures across the server and repository. They are built
// by the server test harness, including when Cargo checks all targets.
#![cfg(not(test))]

use sandstorm_backend_schema::sandstorm_capnp;
use sandstorm_model::{domain, read_model};
use sandstorm_schema::shell_capnp;

pub mod repository;
pub mod storage;
use storage::{
    account_purge, application_error, github, google, grain, mail, mongo_bootstrap, oauth, oidc,
    powerbox, transfers, transport,
};
