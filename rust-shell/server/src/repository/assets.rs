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
    pub content: Option<Binary>,
    pub length: usize,
    pub mime_type: String,
    pub encoding: Option<String>,
}

impl Repository {
    pub(crate) async fn public_asset_exists(&self, id: &str) -> Result<bool, Error> {
        Ok(self
            .db
            .collection::<mongodb::bson::Document>("staticAssets")
            .find_one(doc! {"_id": id})
            .projection(doc! {"_id": 1})
            .await
            .map_err(super::storage_error("assets.public"))?
            .is_some())
    }

    pub(crate) async fn public_asset(
        &self,
        id: &str,
        with_content: bool,
    ) -> Result<Option<PublicAsset>, Error> {
        let mut projection = doc! {"mimeType":1,"encoding":1,"length":{"$binarySize":"$content"}};
        if with_content {
            projection.insert("content", 1);
        }
        self.db
            .collection::<PublicAsset>("staticAssets")
            .find_one(doc! {"_id":id})
            .projection(projection)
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header, Request, StatusCode},
        middleware, Router,
    };
    use std::{sync::Arc, time::Duration};
    use tower::ServiceExt;

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn static_host_revalidates_assets_and_rejects_unknown_uploads_before_reading() {
        let (_dir, _mongo, repo) = super::super::test_replica::fixture().await;
        let host = "static.example.org";
        let content = Binary {
            subtype: mongodb::bson::spec::BinarySubtype::Generic,
            bytes: b"fixture".to_vec(),
        };
        repo.db
            .collection::<mongodb::bson::Document>("staticAssets")
            .insert_one(doc! {"_id":"known", "mimeType":"text/plain", "content":content})
            .await
            .unwrap();
        let metadata = repo.public_asset("known", false).await.unwrap().unwrap();
        assert!(metadata.content.is_none());
        let app = Router::new()
            .fallback(|| async { StatusCode::BAD_GATEWAY })
            .layer(middleware::from_fn_with_state(
                (Arc::<str>::from(host), repo),
                crate::static_host::dispatch,
            ));
        for method in [axum::http::Method::GET, axum::http::Method::HEAD] {
            let request = Request::builder()
                .method(method.clone())
                .uri("/known")
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_LENGTH], "7");
            let body = axum::body::to_bytes(response.into_body(), 7).await.unwrap();
            if method == axum::http::Method::HEAD {
                assert!(body.is_empty());
            } else {
                assert_eq!(body.as_ref(), b"fixture");
            }
        }
        for (path, status) in [
            ("/known", StatusCode::NOT_MODIFIED),
            ("/gone", StatusCode::NOT_FOUND),
            ("/identicon/", StatusCode::NOT_FOUND),
        ] {
            let request = Request::head(path)
                .header(header::HOST, host)
                .header(header::IF_NONE_MATCH, "\"permanent\"")
                .body(Body::empty())
                .unwrap();
            assert_eq!(app.clone().oneshot(request).await.unwrap().status(), status);
        }
        let body = Body::from_stream(futures::stream::pending::<
            Result<axum::body::Bytes, std::io::Error>,
        >());
        let request = Request::post("/expired")
            .header(header::HOST, host)
            .body(body)
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
