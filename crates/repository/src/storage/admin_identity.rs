use crate::shell_capnp::admin_identity as api;
use mongodb::bson::Document;
pub struct Saved {
    pub kind: api::Kind,
    pub fields: Document,
    pub port: u16,
    pub enabled: bool,
    pub has_secret: bool,
    pub reset_from: String,
}
pub struct Edit {
    pub kind: api::Kind,
    pub fields: Document,
    pub port: u16,
    pub secret: Option<String>,
    pub refresh_discovery: bool,
}
