//! Streaming SPKs stay in the C++ verifier; Rust never unpacks executable files.
use super::{Backend, Error};
use crate::{domain::VerifiedPackage, sandstorm_capnp::package_capnp::manifest};
use futures::{Stream, StreamExt};
use sha2::{Digest, Sha256};

fn info(
    id: String,
    app_id: capnp::text::Reader<'_>,
    manifest: manifest::Reader<'_>,
    fingerprint: capnp::text::Reader<'_>,
) -> capnp::Result<VerifiedPackage> {
    let mut message = capnp::message::Builder::new_default();
    message.set_root(manifest)?;
    Ok(VerifiedPackage {
        id,
        app_id: app_id.to_str()?.into(),
        manifest: capnp::serialize::write_message_to_words(&message),
        fingerprint: fingerprint.to_str()?.into(),
    })
}
pub struct StagedPackage {
    pub id: String,
    connection: super::Connection,
    upload: crate::sandstorm_capnp::backend_capnp::backend::package_upload_stream::Client,
}

impl StagedPackage {
    pub async fn save(mut self) -> Result<VerifiedPackage, Error> {
        let mut request = self.upload.save_as_request();
        request.get().set_package_id(&self.id);
        self.connection
            .run("save package", async move {
                let response = request.send().promise.await?;
                let result = response.get()?;
                info(
                    self.id,
                    result.get_app_id()?,
                    result.get_manifest()?,
                    result.get_author_pgp_key_fingerprint()?,
                )
            })
            .await
    }
}

impl Backend {
    pub async fn delete_package(&self, id: &str) -> Result<(), Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.delete_package_request();
        request.get().set_package_id(id);
        connection
            .run("delete unused package", request.send().promise)
            .await?;
        Ok(())
    }

    pub async fn package(&self, id: &str) -> Result<Option<VerifiedPackage>, Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.try_get_package_request();
        request.get().set_package_id(id);
        let response = connection
            .run("read verified package", request.send().promise)
            .await?;
        let read = || {
            let result = response.get()?;
            if !result.has_app_id() || result.get_app_id()?.is_empty() {
                return Ok(None);
            }
            info(
                id.into(),
                result.get_app_id()?,
                result.get_manifest()?,
                result.get_author_pgp_key_fingerprint()?,
            )
            .map(Some)
        };
        read().map_err(super::rpc_error("read verified package"))
    }
    pub async fn receive_package<S>(
        &self,
        stream: S,
        expected: Option<&str>,
    ) -> Result<VerifiedPackage, Error>
    where
        S: Stream<Item = Result<axum::body::Bytes, String>> + Unpin,
    {
        self.stage_package(stream, expected).await?.save().await
    }

    pub async fn stage_package<S>(
        &self,
        stream: S,
        expected: Option<&str>,
    ) -> Result<StagedPackage, Error>
    where
        S: Stream<Item = Result<axum::body::Bytes, String>> + Unpin,
    {
        let mut connection = self.connect().await?;
        let client = connection.client.clone();
        let (id, upload) = connection
            .run("verify package", async move {
                let mut stream = stream;
                let response = client.install_package_request().send().promise.await?;
                let upload = response.get()?.get_stream()?;
                let bytes: crate::sandstorm_capnp::util_capnp::byte_stream::Client =
                    crate::sandstorm_capnp::util_capnp::byte_stream::Client {
                        client: upload.client.clone(),
                    };
                let mut digest = Sha256::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(capnp::Error::failed)?;
                    digest.update(&chunk);
                    for part in chunk.chunks(64 * 1024) {
                        let mut request = bytes.write_request();
                        request.get().set_data(part);
                        request.send().await?;
                    }
                }
                let id: String = digest.finalize()[..16]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                if expected.is_some_and(|expected| expected != id) {
                    return Err(capnp::Error::failed(
                        "Package hash does not match the requested package.".into(),
                    ));
                }
                bytes.done_request().send().promise.await?;
                // Fence deletion before the caller reserves or rechecks this generation in Mongo.
                let mut bind = upload.bind_package_request();
                bind.get().set_package_id(&id);
                bind.send().promise.await?;
                Ok((id, upload))
            })
            .await?;
        Ok(StagedPackage {
            id,
            connection,
            upload,
        })
    }
}
