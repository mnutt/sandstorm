#[derive(Debug, PartialEq, Eq)]
pub enum GrainProgress {
    Queued,
    Waiting,
    Ready,
    Gone,
}

pub struct DeletionMail {
    pub target_email: Option<String>,
    pub admin_name: Option<String>,
    pub recipients: Vec<(String, String)>,
}
