//! Native candidate data stays typed from repository discovery to the shell RPC.
use crate::shell_capnp as api;

#[derive(Clone, Debug)]
pub(crate) struct Role {
    pub key: String,
    pub title: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Candidate {
    pub key: String,
    pub title: String,
    pub detail: String,
    pub app_title: String,
    pub icon_src: String,
    pub disabled_reason: String,
    pub roles: Vec<Role>,
    pub oauth_provider: Option<api::HttpOAuthProvider>,
    pub identity: bool,
    pub ui_view: bool,
    pub hosted_object: bool,
    pub payment_acceptor: bool,
    pub url_input: bool,
    pub email_input: bool,
    pub preferred: bool,
}

impl Candidate {
    pub fn titled(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    fn write(&self, mut out: api::powerbox_candidate::Builder<'_>) {
        out.set_key(&self.key);
        out.set_title(&self.title);
        out.set_detail(&self.detail);
        out.set_app_title(&self.app_title);
        out.set_icon_src(&self.icon_src);
        out.set_disabled_reason(&self.disabled_reason);
        out.set_identity(self.identity);
        out.set_ui_view(self.ui_view);
        out.set_hosted_object(self.hosted_object);
        out.set_payment_acceptor(self.payment_acceptor);
        out.set_url_input(self.url_input);
        out.set_email_input(self.email_input);
        out.set_preferred(self.preferred);
        out.set_oauth_provider(self.oauth_provider.unwrap_or(api::HttpOAuthProvider::None));
        let mut roles = out.init_roles(self.roles.len() as u32);
        for (index, role) in self.roles.iter().enumerate() {
            let mut row = roles.reborrow().get(index as u32);
            row.set_key(&role.key);
            row.set_title(&role.title);
        }
    }
}

pub(crate) struct Choices {
    pub candidates: Vec<Candidate>,
    pub legacy: bool,
    pub limited: bool,
    pub has_more: bool,
}

impl Choices {
    pub fn from_bridge(value: &serde_json::Value) -> capnp::Result<Self> {
        let rows = value["candidates"]
            .as_array()
            .ok_or_else(|| capnp::Error::failed("Invalid candidates".into()))?;
        let mut candidates = Vec::with_capacity(rows.len());
        for row in rows {
            let text = |key: &str| super::text(row, key).to_owned();
            let flag = |key: &str| row[key].as_bool().unwrap_or(false);
            let roles = row["roles"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|role| Role {
                    key: super::text(role, "key").into(),
                    title: super::text(role, "title").into(),
                })
                .collect();
            candidates.push(Candidate {
                key: text("key"),
                title: text("title"),
                icon_src: text("iconSrc"),
                detail: text("detail"),
                app_title: text("appTitle"),
                disabled_reason: text("disabledReason"),
                preferred: flag("preferred"),
                roles,
                hosted_object: flag("hostedObject"),
                ui_view: flag("uiView"),
                payment_acceptor: flag("paymentAcceptor"),
                identity: flag("identity"),
                url_input: flag("urlInput"),
                email_input: flag("emailInput"),
                oauth_provider: match super::text(row, "oauthProvider") {
                    "github" => Some(api::HttpOAuthProvider::Github),
                    "google" => Some(api::HttpOAuthProvider::Google),
                    _ => None,
                },
            });
        }
        Ok(Self {
            candidates,
            limited: value["limited"].as_bool().unwrap_or(false),
            legacy: value["legacy"].as_bool().unwrap_or(false),
            has_more: value["hasMore"].as_bool().unwrap_or(false),
        })
    }

    pub fn write(&self, out: api::powerbox_state::Builder<'_>) {
        let mut choices = out.init_choices();
        choices.set_has_more(self.has_more);
        choices.set_legacy(self.legacy);
        choices.set_limited(self.limited);
        let mut rows = choices.init_candidates(self.candidates.len() as u32);
        for (index, candidate) in self.candidates.iter().enumerate() {
            candidate.write(rows.reborrow().get(index as u32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_pages_preserve_candidate_controls_and_legacy_defaults() {
        let page = Choices::from_bridge(&serde_json::json!({
            "hasMore":true, "limited":true, "legacy":true,
            "candidates":[{"key":"first","title":"Contact","preferred":true,"identity":true,
                "roles":[{"key":"all","title":"All my permissions"}]},
                {"key":"second","title":"Connect","oauthProvider":"github","disabledReason":"Disabled"}]
        })).unwrap();
        let mut message = capnp::message::Builder::new_default();
        page.write(message.init_root::<api::powerbox_state::Builder>());
        let state = message
            .get_root_as_reader::<api::powerbox_state::Reader>()
            .unwrap();
        let api::powerbox_state::Choices(rows) = state.which().unwrap() else {
            panic!("expected choices");
        };
        let rows = rows.unwrap();
        assert!(rows.get_limited() && rows.get_has_more() && rows.get_legacy());
        let cards = rows.get_candidates().unwrap();
        let first = cards.get(0);
        assert!(first.get_identity() && first.get_preferred());
        assert!(!first.get_hosted_object());
        assert_eq!(first.get_roles().unwrap().get(0).get_key().unwrap(), "all");
        let second = cards.get(1);
        assert_eq!(
            second.get_oauth_provider().unwrap(),
            api::HttpOAuthProvider::Github
        );
        assert_eq!(second.get_disabled_reason().unwrap(), "Disabled");
    }
}
