//! Immutable image bytes. MIME/encoding fields are data, never arbitrary HTTP headers.
use super::{presentation::string, Error, Repository};
use mongodb::bson::{doc, Binary, Bson};
use serde::Deserialize;

#[derive(Clone, Copy)]
pub enum ImageKind {
    Avatar,
    Icon,
}
pub struct Image {
    pub content: Vec<u8>,
    pub mime_type: &'static str,
    pub gzip: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicAsset {
    pub content: Binary,
    pub mime_type: String,
    pub encoding: Option<String>,
}

impl Repository {
    pub(crate) async fn public_asset(&self, id: &str) -> Result<Option<PublicAsset>, Error> {
        self.db
            .collection::<PublicAsset>("staticAssets")
            .find_one(doc! {"_id":id})
            .projection(doc! {"content":1,"mimeType":1,"encoding":1})
            .await
            .map_err(super::storage_error("assets.public"))
    }

    pub async fn image_asset(&self, id: &str, kind: ImageKind) -> Result<Option<Image>, Error> {
        let Some(asset) = self
            .find("staticAssets", doc! {"_id":id,"refcount":{"$gt":0}})
            .await?
        else {
            return Ok(None);
        };
        let mime = string(&asset, "mimeType");
        let mime_type = match mime.split(';').next().map(str::trim) {
            Some("image/png") => "image/png",
            Some("image/jpeg") => "image/jpeg",
            Some("image/svg+xml") if matches!(kind, ImageKind::Icon) => "image/svg+xml",
            _ => return Ok(None),
        };
        let gzip = match string(&asset, "encoding").as_str() {
            "" => false,
            "gzip" => true,
            _ => return Ok(None),
        };
        let Some(Bson::Binary(content)) = asset.get("content") else {
            return Ok(None);
        };
        Ok(Some(Image {
            content: content.bytes.clone(),
            mime_type,
            gzip,
        }))
    }
}
