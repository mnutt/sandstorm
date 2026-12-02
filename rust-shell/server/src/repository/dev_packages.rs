//! Local spk dev lifecycle, invoked by the privileged mount supervisor after dropping privileges.
use super::{package_manifest, storage_error, writes, Error};
use crate::sandstorm_capnp::package_capnp::manifest;
use mongodb::{
    bson::{doc, oid::ObjectId, DateTime, Document},
    options::ReadConcern,
    ClientSession, Database,
};

/// Installed and development package documents both use their Mongo key as the backend ID.
pub(super) fn package_id(package: &Document) -> Result<&str, super::Error> {
    package
        .get_str("_id")
        .ok()
        .filter(|id| !id.is_empty())
        .ok_or(super::Error::Invalid("Package has no identifier."))
}

pub(crate) async fn run(
    port: u16,
    args: impl Iterator<Item = String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let [operation, package, app, mount_proc]: [String; 4] = args
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Invalid dev package arguments")?;
    let db = crate::mongo_bootstrap::bundled_database(port)?;
    let change = match operation.as_str() {
        "insert" => Change::Insert(doc! {
            "_id": &package, "appId": app, "mountProc": mount_proc.parse::<bool>()?,
            "timestamp": DateTime::now().timestamp_millis() / 1000,
            "rustMountId": ObjectId::new(), "manifest": read_manifest()?,
        }),
        "update" => Change::Update(doc! {
            "timestamp": DateTime::now().timestamp_millis() / 1000,
            "manifest": read_manifest()?,
        }),
        "remove" => Change::Remove,
        "clear" => Change::Clear,
        _ => return Err("Unknown development package operation".into()),
    };
    Ok(apply(&db, &package, &change).await?)
}

enum Change {
    Insert(Document),
    Update(Document),
    Remove,
    Clear,
}

// Publication can insert the first grain while a mount change is scanning the
// app. Both operations must write the same document even for an unmounted app.
pub(super) async fn fence_publication(
    db: &Database,
    tx: &mut ClientSession,
    app: &str,
) -> Result<(), Error> {
    db.collection::<Document>("rustShellDevAppFences")
        .update_one(doc! {"_id":app}, doc! {"$inc":{"revision":1i64}})
        .upsert(true)
        .session(tx)
        .await
        .map_err(super::error::upsert_error("dev.fence"))?;
    Ok(())
}

async fn invalidate(db: &Database, tx: &mut ClientSession, app: &str) -> Result<(), Error> {
    // The existing shutdown dispatcher pins the old supervisor and advances
    // the backend's persistent generation before acknowledging this marker.
    db.collection::<Document>("grains")
        .update_many(
            doc! {"appId":app},
            doc! {"$set":{"rustPendingUpgrade":true},"$inc":{"rustUpgradeGeneration":1i64}},
        )
        .session(tx)
        .await
        .map_err(storage_error("dev.invalidate"))?;
    Ok(())
}

async fn apply(db: &Database, id: &str, change: &Change) -> Result<(), Error> {
    let packages = db.collection::<Document>("devpackages");
    let err = |e| storage_error("dev.change")(e);
    writes::retry_aborted(|| async {
        let mut tx = db.client().start_session().await.map_err(err)?;
        tx.start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await
            .map_err(err)?;
        let key = doc! {"_id":id};
        if matches!(change, Change::Clear) {
            let apps = packages
                .distinct("appId", doc! {})
                .session(&mut tx)
                .await
                .map_err(err)?;
            for app in apps {
                let app = app
                    .as_str()
                    .ok_or(Error::Invalid("Invalid mounted app identifier."))?;
                fence_publication(db, &mut tx, app).await?;
                invalidate(db, &mut tx, app).await?;
            }
            packages
                .delete_many(doc! {})
                .session(&mut tx)
                .await
                .map_err(err)?;
        } else {
            let previous;
            let mount = match change {
                Change::Insert(row) => {
                    packages
                        .insert_one(row)
                        .session(&mut tx)
                        .await
                        .map_err(err)?;
                    row
                }
                Change::Update(fields) => {
                    previous = packages
                        .find_one_and_update(
                            key,
                            doc! {"$set":fields,"$inc":{"rustViewRevision":1}},
                        )
                        .projection(doc! {"appId":1})
                        .session(&mut tx)
                        .await
                        .map_err(err)?
                        .ok_or(Error::Invalid("Development package is no longer mounted."))?;
                    &previous
                }
                Change::Remove => {
                    let Some(row) = packages
                        .find_one_and_delete(key)
                        .projection(doc! {"appId":1})
                        .session(&mut tx)
                        .await
                        .map_err(err)?
                    else {
                        return Ok(());
                    };
                    previous = row;
                    &previous
                }
                Change::Clear => unreachable!(),
            };
            let app = mount
                .get_str("appId")
                .map_err(|_| Error::Invalid("Invalid mounted app identifier."))?;
            fence_publication(db, &mut tx, app).await?;
            // The lowest package ID wins. A lower surviving mount shadows this
            // mutation for all three operations, including removal of a shadow.
            let lower = packages
                .find_one(doc! {"appId":app,"_id":{"$lt":id}})
                .projection(doc! {"_id":1})
                .session(&mut tx)
                .await
                .map_err(err)?;
            if lower.is_none() {
                invalidate(db, &mut tx, app).await?;
            }
        }
        writes::commit_once_more_if_unknown(&mut tx).await
    })
    .await
}

fn read_manifest() -> capnp::Result<Document> {
    let options = capnp::message::ReaderOptions {
        traversal_limit_in_words: Some(manifest::SIZE_LIMIT_IN_WORDS as usize),
        ..Default::default()
    };
    let message = capnp::serialize::read_message(std::io::stdin().lock(), options)?;
    let root = message.get_root::<manifest::Reader<'_>>()?;
    let capnp::dynamic_value::Reader::Struct(value) = root.into() else {
        unreachable!()
    };
    package_manifest::structure(value)
}

#[cfg(test)]
mod tests;
