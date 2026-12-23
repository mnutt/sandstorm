use crate::shell_capnp::admin_monitoring as api;
#[derive(Default)]
pub struct Counts {
    pub users: f64,
    pub grains: f64,
}
pub struct Usage {
    pub recent: Counts,
    pub today: Counts,
    pub stats_token: String,
    pub reporting: api::Reporting,
}
pub struct Sample {
    pub id: String,
    pub timestamp: String,
    pub periods: [Counts; 4],
}
pub struct AppRow {
    pub id: String,
    pub title: String,
    pub periods: [[f64; 3]; 4],
}
impl Counts {
    pub fn write(self, mut out: api::counts::Builder<'_>) {
        out.set_users(self.users);
        out.set_grains(self.grains);
    }
}
