use super::{error, stage_capability, Services};
use crate::{
    repository::{GrainActivity, Repository},
    sandstorm_capnp::activity_capnp::activity_event,
};

pub(crate) async fn read_activity(
    repo: &Repository,
    grain: &str,
    event: activity_event::Reader<'_>,
    services: Option<&Services>,
) -> capnp::Result<Option<GrainActivity>> {
    let users = event.get_users()?;
    if users.iter().any(|user| user.has_identity()) {
        // Staging an identity calls the app before the publication transaction.
        if let Some(session) = services {
            session.authorize().await?;
        }
        if !repo
            .activity_type_is_current(grain, event.get_type())
            .await
            .map_err(|_| capnp::Error::failed("Invalid activity type".into()))?
        {
            return Ok(None);
        }
    }
    let mut activity = GrainActivity::read(event)?;
    for user in users {
        if user.has_identity() {
            let (stage, token) = stage_capability(user.get_identity()?.client).await?;
            let leaf = repo
                .consume_identity_proof(&stage, &token)
                .await
                .map_err(|_| capnp::Error::failed("Invalid activity identity".into()))?;
            activity.add_user(
                leaf,
                user.get_mentioned() || user.get_subscribed(),
                user.get_can_view(),
            );
        }
    }
    Ok(Some(activity))
}

impl Services {
    pub(super) async fn record_activity(
        &self,
        event: activity_event::Reader<'_>,
    ) -> capnp::Result<()> {
        let grain = &self.launch.start.grain;
        let Some(activity) = read_activity(&self.repo, grain, event, Some(self)).await? else {
            return Ok(());
        };
        let session = crate::repository::ActivitySession {
            id: &self.id,
            launch: &self.launch,
            info: &self.info,
            mask: &self.mask,
        };
        self.repo
            .record_activity(grain, &activity, Some(session))
            .await
            .map_err(error)
    }
}
