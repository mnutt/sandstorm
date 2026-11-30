//! Canonical manifest data mapped to Mongo, with binary assets stored separately.
use super::{unavailable, Error};
use capnp::dynamic_value::Reader as Value;
use mongodb::bson::{spec::BinarySubtype, Binary, Bson, Document};

pub(super) fn decode(bytes: &[u8]) -> Result<Document, Error> {
    let decode = || -> capnp::Result<Document> {
        let message = capnp::serialize::read_message(&mut &*bytes, crate::transport::options())?;
        let manifest =
            message.get_root::<crate::sandstorm_capnp::package_capnp::manifest::Reader<'_>>()?;
        match manifest.into() {
            Value::Struct(value) => structure(value),
            _ => unreachable!(),
        }
    };
    decode().map_err(|_| unavailable())
}
pub(super) fn structure(value: capnp::dynamic_struct::Reader<'_>) -> capnp::Result<Document> {
    let mut result = Document::new();
    for field in value.get_schema().get_fields()? {
        if value.has(field)? {
            result.insert(
                field.get_proto().get_name()?.to_str()?,
                bson(value.get(field)?)?,
            );
        }
    }
    Ok(result)
}
fn binary(bytes: Vec<u8>) -> Bson {
    Binary {
        subtype: BinarySubtype::Generic,
        bytes,
    }
    .into()
}
pub(super) fn stored_pointer(value: capnp::any_pointer::Reader<'_>) -> capnp::Result<Bson> {
    if value.target_size()?.cap_count != 0 {
        return Err(capnp::Error::failed(
            "Persistent data contains a capability".into(),
        ));
    }
    let mut message = capnp::message::Builder::new_default();
    message.set_root(value)?;
    Ok(binary(capnp::serialize::write_message_to_words(&message)))
}

fn bson(value: Value<'_>) -> capnp::Result<Bson> {
    Ok(match value {
        Value::Void => Bson::Null,
        Value::Bool(v) => v.into(),
        Value::Int8(v) => i32::from(v).into(),
        Value::Int16(v) => i32::from(v).into(),
        Value::Int32(v) => v.into(),
        Value::Int64(v) => v.to_string().into(),
        Value::UInt8(v) => i32::from(v).into(),
        Value::UInt16(v) => i32::from(v).into(),
        Value::UInt32(v) => i64::from(v).into(),
        // JS's canonical Cap'n Proto adapter represents 64-bit integers as strings.
        Value::UInt64(v) => v.to_string().into(),
        Value::Float32(v) => f64::from(v).into(),
        Value::Float64(v) => v.into(),
        Value::Text(v) => v.to_str()?.into(),
        Value::Data(v) => binary(v.to_vec()),
        Value::Enum(v) => match v.get_enumerant()? {
            Some(e) => e.get_proto().get_name()?.to_str()?.into(),
            None => i32::from(v.get_value()).into(),
        },
        Value::Struct(v) => structure(v)?.into(),
        Value::List(v) => (0..v.len())
            .map(|i| bson(v.get(i)?))
            .collect::<capnp::Result<Vec<_>>>()?
            .into(),
        Value::AnyPointer(v) => stored_pointer(v)?,
        Value::Capability(_) => {
            return Err(capnp::Error::failed(
                "Unexpected capability in manifest".into(),
            ))
        }
    })
}

use super::{error::storage_error, Repository};
use base64::{engine::general_purpose::STANDARD, Engine};
use mongodb::{
    bson::{doc, oid::ObjectId},
    ClientSession,
};
use sha2::{Digest, Sha256};
impl Repository {
    async fn package_asset(
        &self,
        tx: &mut ClientSession,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<String, Error> {
        let mut digest = Sha256::new();
        digest.update(format!("{mime}\nundefined\n"));
        digest.update(&bytes);
        let hash = STANDARD.encode(digest.finalize());
        let assets = self.db.collection::<Document>("staticAssets");
        if let Some(row) = assets
            .find_one_and_update(
                doc! {"hash":&hash,"refcount":{"$gte":1}},
                doc! {"$inc":{"refcount":1}},
            )
            .session(&mut *tx)
            .await
            .map_err(storage_error("package.asset"))?
        {
            return Ok(super::presentation::string(&row, "_id"));
        }
        let id = ObjectId::new().to_hex();
        assets
            .insert_one(
                doc! {"_id":&id,"hash":hash,"refcount":1,"mimeType":mime,"content":binary(bytes)},
            )
            .session(tx)
            .await
            .map_err(storage_error("package.asset"))?;
        Ok(id)
    }
    async fn package_text(&self, tx: &mut ClientSession, text: &mut Document) -> Result<(), Error> {
        if let Some(Bson::String(value)) = text.remove("defaultText") {
            text.insert(
                "defaultTextAssetId",
                self.package_asset(tx, "text/plain", value.into_bytes())
                    .await?,
            );
        }
        if let Ok(rows) = text.get_array_mut("localizations") {
            for row in rows {
                if let Some(row) = row.as_document_mut() {
                    if let Some(Bson::String(value)) = row.remove("text") {
                        row.insert(
                            "assetId",
                            self.package_asset(tx, "text/plain", value.into_bytes())
                                .await?,
                        );
                    }
                }
            }
        }
        Ok(())
    }
    pub(super) async fn extract_package_assets(
        &self,
        tx: &mut ClientSession,
        manifest: &mut Document,
    ) -> Result<(), Error> {
        let Ok(metadata) = manifest.get_document_mut("metadata") else {
            return Ok(());
        };
        if let Ok(icons) = metadata.get_document_mut("icons") {
            icons.remove("market");
            icons.remove("marketBig");
            for name in ["appGrid", "grain"] {
                let Some(Bson::Document(mut icon)) = icons.remove(name) else {
                    continue;
                };
                if let Some(Bson::String(svg)) = icon.remove("svg") {
                    icon.insert(
                        "assetId",
                        self.package_asset(tx, "image/svg+xml", svg.into_bytes())
                            .await?,
                    );
                    icon.insert("format", "svg");
                } else if let Some(Bson::Document(png)) = icon.remove("png") {
                    let first = png.get_binary_generic("dpi1x").ok();
                    let second = png.get_binary_generic("dpi2x").ok();
                    let Some(normal) = first.or(second) else {
                        continue;
                    };
                    icon.insert(
                        "assetId",
                        self.package_asset(tx, "image/png", normal.clone()).await?,
                    );
                    icon.insert("format", "png");
                    if let (Some(_), Some(second)) = (first, second) {
                        icon.insert(
                            "assetId2xDpi",
                            self.package_asset(tx, "image/png", second.clone()).await?,
                        );
                    }
                } else {
                    continue;
                }
                icons.insert(name, icon);
            }
        }
        if let Ok(license) = metadata.get_document_mut("license") {
            for key in ["proprietary", "publicDomain", "notices"] {
                if let Ok(text) = license.get_document_mut(key) {
                    self.package_text(tx, text).await?;
                }
            }
        }
        for key in ["description", "changeLog"] {
            if let Ok(text) = metadata.get_document_mut(key) {
                self.package_text(tx, text).await?;
            }
        }
        if let Ok(author) = metadata.get_document_mut("author") {
            author.remove("pgpSignature");
        }
        metadata.remove("pgpKeyring");
        metadata.remove("screenshots");
        Ok(())
    }
}
