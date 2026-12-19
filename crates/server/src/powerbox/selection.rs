use super::{api, powerbox_selection};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub(super) struct Selection<'a> {
    pub key: &'a str,
    #[serde(flatten)]
    pub action: Action<'a>,
}

#[derive(Serialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub(super) enum Action<'a> {
    Direct,
    Hosted,
    Identity {
        role: &'a str,
    },
    View {
        role: &'a str,
    },
    Url {
        url: &'a str,
    },
    SendEmail {
        email: &'a str,
    },
    VerifyEmail {
        code: &'a str,
    },
    #[serde(rename = "oauthStart")]
    StartOAuth,
    #[serde(rename = "oauthFinish")]
    FinishOAuth,
}

impl<'a> Selection<'a> {
    pub fn read(wire: powerbox_selection::Reader<'a>) -> capnp::Result<Self> {
        use powerbox_selection::Which;
        let action = match wire.which()? {
            Which::Direct(()) => Action::Direct,
            Which::Hosted(()) => Action::Hosted,
            Which::Identity(v) => Action::Identity { role: v?.to_str()? },
            Which::View(v) => Action::View { role: v?.to_str()? },
            Which::Reserved(()) => {
                return Err(capnp::Error::failed(
                    "Unsupported Powerbox selection".into(),
                ))
            }
            Which::Url(v) => Action::Url { url: v?.to_str()? },
            Which::SendEmail(v) => Action::SendEmail {
                email: v?.to_str()?,
            },
            Which::VerifyEmail(v) => Action::VerifyEmail { code: v?.to_str()? },
            Which::StartOAuth(()) => Action::StartOAuth,
            Which::FinishOAuth(()) => Action::FinishOAuth,
        };
        Ok(Self {
            key: wire.get_key()?.to_str()?,
            action,
        })
    }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(super) enum Outcome {
    Provider {
        title: String,
        origin: String,
        url: String,
    },
    Oauth {
        request: String,
        url: String,
    },
    Email {
        address: String,
    },
    Complete {
        token: String,
        #[serde(default)]
        descriptor: String,
    },
    Waiting,
}

pub(super) fn bridge_outcome(
    value: serde_json::Value,
) -> Result<Outcome, crate::application_error::Error> {
    let invalid = || {
        (
            super::StatusCode::BAD_GATEWAY,
            "Invalid selection response.".into(),
        )
    };
    if value["status"] == "rejected" {
        #[derive(Deserialize)]
        struct Rejection {
            code: u16,
            message: String,
        }
        let rejection: Rejection = serde_json::from_value(value).map_err(|_| invalid())?;
        let code = super::StatusCode::from_u16(rejection.code).map_err(|_| invalid())?;
        if super::correctable_selection(code) {
            return Err((code, rejection.message));
        }
        return Err(invalid());
    }
    serde_json::from_value(value).map_err(|_| invalid())
}

impl Outcome {
    pub fn write(self, mut out: api::powerbox_state::Builder<'_>) {
        match self {
            Self::Provider { title, origin, url } => {
                let mut v = out.init_provider();
                v.set_title(title.as_str());
                v.set_origin(origin.as_str());
                v.set_url(url.as_str());
            }
            Self::Oauth { request, url } => {
                let mut v = out.init_oauth();
                v.set_request(request.as_str());
                v.set_url(url.as_str());
            }
            Self::Email { address } => out.set_email(address.as_str()),
            Self::Complete { token, descriptor } => {
                let mut v = out.init_complete();
                v.set_token(token.as_str());
                v.set_descriptor(descriptor.as_str());
            }
            Self::Waiting => out.set_waiting(()),
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_confirmed_bridge_rejections_preserve_the_policy_status() {
        let rejection = |code| json!({"status":"rejected","code":code,"message":"denied"});
        assert_eq!(
            bridge_outcome(rejection(403)).unwrap_err().0,
            super::super::StatusCode::FORBIDDEN
        );
        assert_eq!(
            bridge_outcome(rejection(500)).unwrap_err().0,
            super::super::StatusCode::BAD_GATEWAY
        );
    }

    #[test]
    fn completion_without_descriptor_writes_complete_union() {
        let outcome: Outcome =
            serde_json::from_value(json!({"status":"complete","token":"example"})).unwrap();
        let mut message = capnp::message::Builder::new_default();
        outcome.write(message.init_root());
        let state = message
            .get_root_as_reader::<api::powerbox_state::Reader>()
            .unwrap();
        let api::powerbox_state::Which::Complete(value) = state.which().unwrap() else {
            panic!("expected complete selection");
        };
        let value = value.unwrap();
        assert_eq!(value.get_token().unwrap().to_str().unwrap(), "example");
        assert_eq!(value.get_descriptor().unwrap().to_str().unwrap(), "");
    }
}
