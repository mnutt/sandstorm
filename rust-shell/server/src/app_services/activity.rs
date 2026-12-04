use super::{error, stage_capability, Services};
use crate::{
    repository::{GrainActivity, Repository},
    sandstorm_capnp::activity_capnp::activity_event,
};

pub(crate) enum Source<'a> {
    Session(&'a Services),
    Background {
        generation: u32,
        view: Option<crate::sandstorm_capnp::grain_capnp::ui_view::Client>,
    },
}

pub(crate) async fn read_activity(
    repo: &Repository,
    grain: &str,
    event: activity_event::Reader<'_>,
    source: Source<'_>,
) -> capnp::Result<Option<GrainActivity>> {
    let users = event.get_users()?;
    let generation = match &source {
        Source::Session(session) => session.launch.start.generation,
        Source::Background { generation, .. } => *generation,
    };
    if matches!(source, Source::Background { .. }) || users.iter().any(|user| user.has_identity()) {
        // Keep app RPCs outside the publication transaction.
        if let Source::Session(session) = &source {
            session.authorize().await?;
        }
        let status = || repo.activity_type_is_current(grain, event.get_type(), generation);
        let mut current = status().await.map_err(error)?;
        if current.is_none() {
            if let Source::Background {
                view: Some(view), ..
            } = source
            {
                let response = view.get_view_info_request().send().promise.await?;
                let capnp::dynamic_value::Reader::Struct(value) = response.get()?.into() else {
                    unreachable!()
                };
                let info = Repository::session_view_info(value)?;
                repo.cache_background_schema(grain, generation, info)
                    .await
                    .map_err(error)?;
                current = status().await.map_err(error)?;
            }
        }
        if !current.ok_or_else(|| capnp::Error::failed("Missing grain activity schema".into()))? {
            return Ok(None);
        }
    }
    let mut activity = GrainActivity::read(event, generation)?;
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
        let Some(activity) = read_activity(&self.repo, grain, event, Source::Session(self)).await?
        else {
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
