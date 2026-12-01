//! Public discovery records explicitly published by an API token issuer.
use super::{storage_error, Error, Repository};
use mongodb::bson::{doc, Bson};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct ApiResource {
    #[serde(rename = "type")]
    pub mime_type: Option<String>,
    pub language: Option<String>,
    pub encoding: Option<String>,
    pub body: Bson,
}

#[derive(Deserialize)]
struct ResourceLookup {
    resource: Option<ApiResource>,
}

#[derive(Deserialize)]
struct DavLookup {
    dav: Option<Vec<String>>,
}

impl Repository {
    pub(crate) async fn api_host_resource(
        &self,
        host: &str,
        path: &str,
    ) -> Result<Option<ApiResource>, Error> {
        // Match SandstormDb.escapeMongoKey, which replaces only the first occurrence of each.
        // $getField treats the entire stored key as a literal, including any remaining dots.
        let key = path.replacen('.', "．", 1).replacen('$', "＄", 1);
        let row = self.db.collection::<ResourceLookup>("apiHosts").find_one(doc! {"_id":host,"revoked":{"$ne":true}})
            .projection(doc! {"_id":0,"resource":{"$getField":{"field":{"$literal":key},"input":"$resources"}}})
            .await.map_err(storage_error("api_hosts.resource"))?;
        Ok(row.and_then(|r| r.resource))
    }

    pub(crate) async fn api_host_dav(&self, host: &str) -> Result<Option<Vec<String>>, Error> {
        let row = self
            .db
            .collection::<DavLookup>("apiHosts")
            .find_one(doc! {"_id":host,"revoked":{"$ne":true}})
            .projection(doc! {"_id":0,"dav":"$options.dav"})
            .await
            .map_err(storage_error("api_hosts.dav"))?;
        Ok(row.and_then(|r| r.dav))
    }
}
