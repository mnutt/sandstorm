//! Local spk dev lifecycle, invoked by the privileged mount supervisor after dropping privileges.
use super::{package_manifest, storage_error};
use crate::sandstorm_capnp::package_capnp::manifest;
use mongodb::bson::{doc, DateTime, Document};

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
    let packages = db.collection::<Document>("devpackages");
    let key = doc! {"_id": &package};
    match operation.as_str() {
        "insert" | "update" => {
            let fields = doc! {
                "timestamp": DateTime::now().timestamp_millis() / 1000,
                "manifest": read_manifest()?,
            };
            if operation == "insert" {
                let mut row = key;
                row.extend(fields);
                row.insert("appId", app);
                row.insert("mountProc", mount_proc.parse::<bool>()?);
                packages
                    .insert_one(row)
                    .await
                    .map_err(storage_error("dev.insert"))?;
            } else {
                let updated = packages
                    .update_one(key, doc! {"$set": fields,"$inc":{"rustViewRevision":1}})
                    .await
                    .map_err(storage_error("dev.update"))?;
                if updated.matched_count == 0 {
                    return Err("Development package is no longer mounted".into());
                }
            }
        }
        "remove" => {
            packages
                .delete_one(key)
                .await
                .map_err(storage_error("dev.remove"))?;
        }
        "clear" => {
            packages
                .delete_many(doc! {})
                .await
                .map_err(storage_error("dev.clear"))?;
        }
        _ => return Err("Unknown development package operation".into()),
    }
    Ok(())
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
