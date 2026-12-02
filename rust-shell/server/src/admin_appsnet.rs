//! Account-bound administration of preinstalled packages and network grants.
use crate::{repository::Repository, shell_capnp::admin_resources as rpc, workflow::failure};
use std::rc::Rc;

pub(crate) struct Service(pub crate::session::Session);

pub(crate) struct App {
    pub id: String,
    pub name: String,
    pub description: String,
    pub package: String,
    pub selected: Option<String>,
    pub suite: &'static str,
    pub status: String,
    pub progress: f64,
}

pub(crate) struct Change {
    pub id: String,
    pub expected: Option<String>,
    pub select: bool,
    pub package: String,
}

pub(crate) struct Grant {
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

impl Service {
    fn repo(&self) -> capnp::Result<&Repository> {
        self.0
            .repository
            .as_deref()
            .ok_or_else(|| capnp::Error::failed("Account storage unavailable.".into()))
    }
}

impl rpc::Server for Service {
    async fn apps(
        self: Rc<Self>,
        _: rpc::AppsParams,
        mut results: rpc::AppsResults,
    ) -> capnp::Result<()> {
        let rows = match self.repo()?.resource_apps(&self.0.token).await {
            Ok(rows) => rows,
            Err(e) => return failure(e.into(), results.get().init_result().init_failure()),
        };
        let mut out = results.get().init_result().initn_value(rows.len() as u32);
        for (i, app) in rows.into_iter().enumerate() {
            let mut row = out.reborrow().get(i as u32);
            row.set_id(app.id);
            row.set_name(app.name);
            row.set_description(app.description);
            row.set_package_id(app.package);
            row.set_selected(app.selected.is_some());
            row.set_selected_package(app.selected.unwrap_or_default());
            row.set_suite(app.suite);
            row.set_status(app.status);
            row.set_progress(app.progress);
        }
        Ok(())
    }

    async fn save_apps(
        self: Rc<Self>,
        params: rpc::SaveAppsParams,
        mut results: rpc::SaveAppsResults,
    ) -> capnp::Result<()> {
        let mut changes = Vec::new();
        for item in params.get()?.get_changes()? {
            changes.push(Change {
                id: item.get_id()?.to_str()?.to_owned(),
                expected: if item.get_expected_selected() {
                    Some(item.get_expected_package()?.to_str()?.to_owned())
                } else {
                    None
                },
                select: item.get_select(),
                package: item.get_package_id()?.to_str()?.to_owned(),
            });
        }
        match self
            .repo()?
            .change_resource_apps(&self.0.token, &changes)
            .await
        {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }

    async fn grants(
        self: Rc<Self>,
        params: rpc::GrantsParams,
        mut results: rpc::GrantsResults,
    ) -> capnp::Result<()> {
        let (rows, next) = match self
            .repo()?
            .resource_grants_page(&self.0.token, params.get()?.get_after()?.to_str()?)
            .await
        {
            Ok(rows) => rows,
            Err(e) => return failure(e.into(), results.get().init_result().init_failure()),
        };
        results.get().set_next(next);
        let mut out = results.get().init_result().initn_value(rows.len() as u32);
        for (i, grant) in rows.into_iter().enumerate() {
            let mut row = out.reborrow().get(i as u32);
            row.set_id(grant.id);
            row.set_kind(grant.kind);
            row.set_revoked(grant.revoked);
            row.set_created(grant.created);
            row.set_introducer(grant.introducer);
            row.set_introducer_id(grant.introducer_id);
            row.set_recipient(grant.recipient);
            row.set_owner(grant.owner);
            row.set_grain_id(grant.grain_id);
            row.set_app_id(grant.app_id);
            row.set_app_title(grant.app_title);
            row.set_icon(grant.icon);
            row.set_introducer_picture(grant.introducer_picture);
            row.set_owner_picture(grant.owner_picture);
        }
        Ok(())
    }

    async fn grant(
        self: Rc<Self>,
        params: rpc::GrantParams,
        mut results: rpc::GrantResults,
    ) -> capnp::Result<()> {
        match self
            .repo()?
            .create_network_grant(&self.0.token, params.get()?.get_kind()?)
            .await
        {
            Ok(url) => {
                results.get().init_result().init_value().set_url(url);
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }

    async fn revoke(
        self: Rc<Self>,
        params: rpc::RevokeParams,
        mut results: rpc::RevokeResults,
    ) -> capnp::Result<()> {
        match self
            .repo()?
            .revoke_network_grant(&self.0.token, params.get()?.get_id()?.to_str()?)
            .await
        {
            Ok(()) => {
                results.get().init_result().init_value();
                Ok(())
            }
            Err(e) => failure(e.into(), results.get().init_result().init_failure()),
        }
    }
}
