//! Initialize the bundled single-node replica set before starting the standalone shell.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use mongodb::{
    bson::doc,
    error::ErrorKind,
    options::{ClientOptions, Credential, ServerAddress},
    Client, Database,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

fn password(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 1024 {
        return Err(io::Error::other("Invalid Mongo password file"));
    }
    let mut value = String::new();
    file.take(1025).read_to_string(&mut value)?;
    let value = value.trim();
    if value.is_empty() || value.len() > 1024 {
        return Err(io::Error::other("Invalid Mongo password"));
    }
    Ok(value.to_owned())
}

fn pending_password(dir: &Path) -> io::Result<String> {
    let path = dir.join("passwd.pending");
    match password(&path) {
        Ok(p) => return Ok(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| io::Error::other("Could not generate Mongo password"))?;
    let value = URL_SAFE_NO_PAD.encode(bytes);
    let mut secret = tempfile::NamedTempFile::new_in(dir)?;
    // Preserve access for local Sandstorm administrators in the installation group.
    secret
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o640))?;
    secret.write_all(value.as_bytes())?;
    secret.as_file().sync_all()?;
    match secret.persist_noclobber(&path) {
        Ok(_) => {
            File::open(dir)?.sync_all()?;
            Ok(value)
        }
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => password(&path),
        Err(e) => Err(e.error),
    }
}

fn admin(port: u16, secret: Option<&str>) -> io::Result<Database> {
    let options = ClientOptions::builder()
        .hosts(vec![ServerAddress::Tcp {
            host: "127.0.0.1".into(),
            port: Some(port),
        }])
        .direct_connection(true)
        .connect_timeout(Duration::from_secs(3))
        .server_selection_timeout(Duration::from_secs(3))
        .credential(secret.map(|p| {
            Credential::builder()
                .username("sandstorm".to_owned())
                .password(p.to_owned())
                .source("admin".to_owned())
                .build()
        }))
        .build();
    Client::with_options(options)
        .map(|c| c.database("admin"))
        .map_err(|_| io::Error::other("Invalid Mongo connection options"))
}

pub(crate) fn bundled_database(port: u16) -> io::Result<Database> {
    let secret = password(Path::new("/var/mongo/passwd"))?;
    Ok(admin(port, Some(&secret))?.client().database("meteor"))
}

async fn writable(admin: &Database) -> io::Result<()> {
    loop {
        match admin.run_command(doc! {"hello":1}).await {
            Ok(hello)
                if hello.get_bool("isWritablePrimary").unwrap_or(false)
                    && hello.get_str("setName").ok() == Some("ssrs") =>
            {
                return Ok(())
            }
            Err(e) if matches!(*e.kind, ErrorKind::Authentication { .. }) => {
                return Err(io::Error::other("Mongo authentication failed"))
            }
            _ => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
}

async fn initialize(port: u16, dir: &Path) -> io::Result<()> {
    let target = dir.join("passwd");
    match password(&target) {
        Ok(secret) => {
            writable(&admin(port, Some(&secret))?).await?;
            let pending = dir.join("passwd.pending");
            // A crash between link and unlink can leave two names for the same secret.
            if let Ok(staged) = fs::symlink_metadata(&pending) {
                let committed = target.metadata()?;
                if staged.dev() == committed.dev() && staged.ino() == committed.ino() {
                    remove_pending(&pending)?;
                    File::open(dir)?.sync_all()?;
                }
            }
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    // The pending file is durable before any Mongo mutation. If createUser's reply is
    // lost or the process exits, authenticate with the same secret before publishing it.
    let secret = pending_password(dir)?;
    let local = admin(port, None)?;
    let hello = local
        .run_command(doc! {"hello":1})
        .await
        .map_err(|_| io::Error::other("Could not reach bundled Mongo"))?;
    match hello.get_str("setName").ok() {
        Some("ssrs") => (),
        Some(_) => return Err(io::Error::other("Unexpected Mongo replica set")),
        None => {
            let init = local.run_command(doc!{"replSetInitiate":{"_id":"ssrs","members":[{"_id":0,"host":format!("localhost:{port}")}]}}).await;
            if let Err(e) = init {
                if !matches!(&*e.kind,ErrorKind::Command(command) if command.code == 23) {
                    return Err(io::Error::other(
                        "Could not initialize the Sandstorm replica set",
                    ));
                }
            }
        }
    }
    writable(&local).await?;
    let mut authenticated = admin(port, Some(&secret))?;
    if let Err(e) = authenticated.run_command(doc! {"ping":1}).await {
        if !matches!(*e.kind, ErrorKind::Authentication { .. }) {
            return Err(io::Error::other(
                "Could not connect to Mongo using pending credentials",
            ));
        }
        let created = local.run_command(doc!{"createUser":"sandstorm","pwd":&secret,
            "roles":["readWriteAnyDatabase","userAdminAnyDatabase","dbAdminAnyDatabase","clusterMonitor"]}).await;
        // The failed login pauses the driver's pool until its next heartbeat.
        // Verify the new user immediately, even if createUser's reply was lost.
        authenticated = admin(port, Some(&secret))?;
        if created.is_err() && authenticated.run_command(doc! {"ping":1}).await.is_err() {
            return Err(io::Error::other(
                "Could not create the Sandstorm Mongo user",
            ));
        }
    }
    writable(&authenticated).await?;
    let pending = dir.join("passwd.pending");
    match fs::hard_link(&pending, &target) {
        Ok(()) => (),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
            ) && password(&target)? == secret => {}
        Err(e) => return Err(e),
    }
    File::open(dir)?.sync_all()?;
    remove_pending(&pending)?;
    File::open(dir)?.sync_all()
}

fn remove_pending(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) async fn run(port: u16) -> io::Result<()> {
    tokio::time::timeout(
        Duration::from_secs(45),
        initialize(port, Path::new("/var/mongo")),
    )
    .await
    .map_err(|_| io::Error::other("Timed out waiting for the Sandstorm Mongo primary"))?
}
