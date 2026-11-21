//! Immutable image bytes. MIME/encoding fields are data, never arbitrary HTTP headers.
use super::{presentation::string, Error, Repository};
use mongodb::bson::{doc, Bson};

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
impl Repository {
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
