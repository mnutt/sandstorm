use serde::{Deserialize, Serialize};
pub const MAX_GRAINS: usize = 10000;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grain {
    #[serde(rename = "_id")]
    pub id: String,
    pub title: String,
    pub app_id: String,
    pub app_version: i64,
    pub package_id: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub last_used: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub grain: Grain,
    pub selected: bool,
    pub local_id: Option<String>,
    pub error: Option<String>,
}
