use super::{
    test_rpc::{self, outcome},
    Repository,
};
use crate::shell_capnp::{
    admin_identity::Kind, result, AccountStateChange, DirectAccess, FailureCode,
};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn admin_rpc_permissions() {
    test_rpc::run(check_permissions).await;
}

fn denied<T: capnp::traits::Owned>(response: result::Reader<'_, T>) {
    assert_eq!(outcome(response).err(), Some(FailureCode::PermissionDenied));
}

async fn check_permissions(repo: Arc<Repository>) -> capnp::Result<()> {
    let alice = test_rpc::login(&repo, "Alice").await;
    let bob = test_rpc::login(&repo, "Bob").await;
    let carol = test_rpc::login(&repo, "Carol").await;
    let admin = alice.shell.account_request().send().pipeline.get_account();
    let member = bob.shell.account_request().send().pipeline.get_account();

    let mut change = admin.set_user_access_request();
    change.get().set_id(alice.id.as_str());
    change.get().set_expected(DirectAccess::Administrator);
    change.get().set_access(DirectAccess::Member);
    let reply = change.send().promise.await?;
    let result::Failure(failure) = reply.get()?.get_result()?.which()? else {
        panic!("self-demotion must fail")
    };
    let failure = failure?;
    assert_eq!(failure.get_code()?, FailureCode::InvalidInput);
    assert!(failure
        .get_message()?
        .to_str()?
        .contains("your own administrative access"));

    let mut suspend = member.change_user_state_request();
    suspend.get().set_id(carol.id.as_str());
    suspend.get().set_expected(AccountStateChange::Activate);
    suspend.get().set_change(AccountStateChange::Suspend);
    denied(suspend.send().promise.await?.get()?.get_result()?);
    let target = carol.shell.account_request().send().pipeline.get_account();
    outcome(
        target
            .read_request()
            .send()
            .promise
            .await?
            .get()?
            .get_result()?,
    )
    .unwrap();

    let config = member
        .admin_configuration_request()
        .send()
        .pipeline
        .get_service();
    denied(
        config
            .read_request()
            .send()
            .promise
            .await?
            .get()?
            .get_result()?,
    );
    // Authorization must precede validation of an invalid network range.
    let mut save = config.save_networking_request();
    save.get()
        .init_settings()
        .set_ip_blacklist("invalid fixture CIDR");
    denied(save.send().promise.await?.get()?.get_result()?);

    let identity = member
        .admin_identity_request()
        .send()
        .pipeline
        .get_service();
    denied(
        identity
            .read_request()
            .send()
            .promise
            .await?
            .get()?
            .get_result()?,
    );
    let mut save = identity.save_request();
    save.get()
        .init_edit()
        .init_config()
        .set_kind(Kind::EmailToken);
    denied(save.send().promise.await?.get()?.get_result()?);
    let mut disable = identity.disable_request();
    disable.get().set_kind(Kind::Github);
    denied(disable.send().promise.await?.get()?.get_result()?);
    let mut logout = identity.sign_out_provider_request();
    logout.get().set_kind(Kind::EmailToken);
    denied(logout.send().promise.await?.get()?.get_result()?);

    // Even a valid draft must be rejected before opening an SMTP connection.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let mut send = identity.test_send_request();
    send.get().set_recipient("forbidden@example.test");
    let mut smtp = send.get().init_edit().init_config();
    smtp.set_kind(Kind::Smtp);
    smtp.set_hostname("127.0.0.1");
    smtp.set_port(listener.local_addr()?.port());
    smtp.set_return_address("denied@example.test");
    denied(send.send().promise.await?.get()?.get_result()?);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    Ok(())
}
