use crate::shell_capnp::admin_resources as rpc;
pub struct App {
    pub id: String,
    pub name: String,
    pub description: String,
    pub package: String,
    pub selected: Option<String>,
    pub suite: &'static str,
    pub status: String,
    pub progress: f64,
}

pub struct Change {
    pub id: String,
    pub expected: Option<String>,
    pub select: bool,
    pub package: String,
}

pub struct Grant {
    pub id: String,
    pub kind: rpc::Kind,
    pub revoked: bool,
    pub created: String,
    pub introducer: String,
    pub introducer_id: String,
    pub recipient: String,
    pub owner: String,
    pub grain_id: String,
    pub app_id: String,
    pub app_title: String,
    pub icon: String,
    pub introducer_picture: String,
    pub owner_picture: String,
}
