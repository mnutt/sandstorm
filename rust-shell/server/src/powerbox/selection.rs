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
    Webkey {
        url: &'a str,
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
    AcceptPayments {
        invoice: Invoice<'a>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Invoice<'a> {
    pub sender: &'a str,
    pub return_address: &'a str,
    pub settings_url: &'a str,
}

impl<'a> Selection<'a> {
    pub fn read(wire: powerbox_selection::Reader<'a>) -> capnp::Result<Self> {
        use powerbox_selection::Which;
        let action = match wire.which()? {
            Which::Direct(()) => Action::Direct,
            Which::Hosted(()) => Action::Hosted,
            Which::Identity(v) => Action::Identity { role: v?.to_str()? },
            Which::View(v) => Action::View { role: v?.to_str()? },
            Which::Webkey(v) => Action::Webkey { url: v?.to_str()? },
            Which::Url(v) => Action::Url { url: v?.to_str()? },
            Which::SendEmail(v) => Action::SendEmail {
                email: v?.to_str()?,
            },
            Which::VerifyEmail(v) => Action::VerifyEmail { code: v?.to_str()? },
            Which::StartOAuth(()) => Action::StartOAuth,
            Which::FinishOAuth(()) => Action::FinishOAuth,
            Which::AcceptPayments(v) => {
                let v = v?;
                Action::AcceptPayments {
                    invoice: Invoice {
                        sender: v.get_sender()?.to_str()?,
                        return_address: v.get_return_address()?.to_str()?,
                        settings_url: v.get_settings_url()?.to_str()?,
                    },
                }
            }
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
