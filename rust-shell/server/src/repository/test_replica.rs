use super::Repository;
use mongodb::bson::doc;
use std::{
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};

pub(super) fn mongod() -> Command {
    let build = std::env::var_os("SANDSTORM_NATIVE_BUILD_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/dev")
        });
    Command::new(build.join("bundle/bin/mongod7"))
}

pub(super) struct Fixture(Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Own a fresh replica set. Never accept a connection string to an existing installation.
pub(super) async fn fixture() -> (tempfile::TempDir, Fixture, std::sync::Arc<Repository>) {
    fixture_with_signup(false).await
}

pub(super) async fn fixture_with_signup(
    allow_uninvited: bool,
) -> (tempfile::TempDir, Fixture, std::sync::Arc<Repository>) {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let process = Fixture(
        mongod()
            .args([
                "--setParameter",
                "enableTestCommands=1",
                "--replSet",
                "fixture",
                "--bind_ip",
                "127.0.0.1",
                "--nounixsocket",
                "--port",
                &port.to_string(),
                "--dbpath",
            ])
            .arg(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let host = format!("127.0.0.1:{port}");
    let client = mongodb::Client::with_uri_str(format!(
        "mongodb://{host}/?directConnection=true&serverSelectionTimeoutMS=1000"
    ))
    .await
    .unwrap();
    let admin = client.database("admin");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(status) = admin.run_command(doc! {"serverStatus":1}).await {
                assert_eq!(
                    status.get("pid").and_then(|v| {
                        mongodb::bson::deserialize_from_bson::<u32>(v.clone()).ok()
                    }),
                    Some(process.0.id())
                );
                break;
            }
        }
        admin
            .run_command(
                doc! {"replSetInitiate":{"_id":"fixture","members":[{"_id":0,"host":&host}]}},
            )
            .await
            .unwrap();
        while !admin
            .run_command(doc! {"hello":1})
            .await
            .unwrap()
            .get_bool("isWritablePrimary")
            .unwrap_or(false)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let repo = Repository::connect(
        &format!("mongodb://{host}/fixture?replicaSet=fixture"),
        "https://example.org",
        "*.example.org",
        false,
        allow_uninvited,
    )
    .await
    .unwrap();
    (dir, process, repo)
}
