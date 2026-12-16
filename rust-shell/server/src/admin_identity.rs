//! Admin capability for configuring native authentication and outgoing mail.
use crate::{
    application_error::Error,
    repository::Repository,
    shell_capnp::{admin_identity as api, empty, result},
    workflow::failure,
};
use mongodb::bson::Document;
use std::rc::Rc;

pub(crate) struct Service(pub crate::session::Session);

// This allowlist is shared by the request decoder and the public response writer.
// Passwords and OAuth secrets only enter through the write-only Edit union.
macro_rules! config_text {
    ($(($key:literal, $get:ident, $set:ident)),* $(,)?) => {
        fn read_fields(input: api::configuration::Reader<'_>) -> capnp::Result<Document> {
            let mut fields = Document::new();
            $(fields.insert($key, input.$get()?.to_str()?.trim());)*
            // Older clients omit these pointers. A present empty string clears the override.
            if input.has_smtp_tls_mode() {
                fields.insert("smtpTlsMode", input.get_smtp_tls_mode()?.to_str()?);
            }
            if input.has_smtp_ca_pem() {
                fields.insert("smtpCaPem", input.get_smtp_ca_pem()?.to_str()?);
            }
            Ok(fields)
        }
        fn write_fields(fields: &Document, out: &mut api::configuration::Builder<'_>) {
            $(out.$set(fields.get_str($key).unwrap_or_default());)*
            out.set_smtp_tls_mode(fields.get_str("smtpTlsMode").unwrap_or_default());
            out.set_smtp_ca_pem(fields.get_str("smtpCaPem").unwrap_or_default());
        }
    };
}
config_text! {
    ("clientId", get_client_id, set_client_id),
    ("serverUrl", get_server_url, set_server_url),
    ("clientAuthMethod", get_client_auth_method, set_client_auth_method),
    ("ldapNamespace", get_ldap_namespace, set_ldap_namespace),
    ("ldapUrl", get_ldap_url, set_ldap_url),
    ("ldapBase", get_ldap_base, set_ldap_base),
    ("ldapSearchUsername", get_ldap_search_username, set_ldap_search_username),
    ("ldapFilter", get_ldap_filter, set_ldap_filter),
    ("ldapNameField", get_ldap_name_field, set_ldap_name_field),
    ("ldapEmailField", get_ldap_email_field, set_ldap_email_field),
    ("ldapSearchBindDn", get_ldap_search_bind_dn, set_ldap_search_bind_dn),
    ("ldapCaCert", get_ldap_ca_cert, set_ldap_ca_cert),
    ("samlEntryPoint", get_saml_entry_point, set_saml_entry_point),
    ("samlLogout", get_saml_logout, set_saml_logout),
    ("samlEntityId", get_saml_entity_id, set_saml_entity_id),
    ("samlPublicCert", get_saml_public_cert, set_saml_public_cert),
    ("hostname", get_hostname, set_hostname),
    ("username", get_username, set_username),
    ("returnAddress", get_return_address, set_return_address),
}
pub(crate) struct Saved {
    pub kind: api::Kind,
    pub fields: Document,
    pub port: u16,
    pub enabled: bool,
    pub has_secret: bool,
    pub reset_from: String,
}
pub(crate) struct Edit {
    pub kind: api::Kind,
    pub fields: Document,
    pub port: u16,
    pub secret: Option<String>,
    pub refresh_discovery: bool,
}
impl Edit {
    fn decode(input: api::edit::Reader<'_>) -> capnp::Result<Self> {
        let config = input.get_config()?;
        Ok(Self {
            kind: config.get_kind()?,
            fields: read_fields(config)?,
            port: config.get_port(),
            refresh_discovery: input.get_refresh_discovery(),
            secret: match input.which()? {
                api::edit::KeepSecret(()) => None,
                api::edit::ReplaceSecret(s) => Some(s?.to_str()?.into()),
            },
        })
    }
}
impl Service {
    fn repo(&self) -> Result<&Repository, Error> {
        self.0
            .repository
            .as_deref()
            .ok_or_else(|| crate::repository::Error::Unavailable.into())
    }
}
fn complete(
    value: Result<(), Error>,
    mut out: result::Builder<'_, empty::Owned>,
) -> capnp::Result<()> {
    match value {
        Ok(()) => {
            out.reborrow().init_value();
            Ok(())
        }
        Err(e) => failure(e, out.init_failure()),
    }
}
impl api::Server for Service {
    async fn read(
        self: Rc<Self>,
        _: api::ReadParams,
        mut results: api::ReadResults,
    ) -> capnp::Result<()> {
        let value =
            async { Ok::<_, Error>(self.repo()?.identity_state(&self.0.token).await?) }.await;
        let out = results.get().init_result();
        let (url, rows) = match value {
            Ok(v) => v,
            Err(e) => return failure(e, out.init_failure()),
        };
        let mut state = out.init_value();
        state.set_main_url(url);
        let mut entries = state.init_entries(rows.len() as u32);
        for (i, row) in rows.into_iter().enumerate() {
            let mut slot = entries.reborrow().get(i as u32);
            slot.set_enabled(row.enabled);
            slot.set_reset_from(row.reset_from);
            slot.set_has_secret(row.has_secret);
            let mut config = slot.init_config();
            config.set_kind(row.kind);
            config.set_port(row.port);
            write_fields(&row.fields, &mut config);
        }
        Ok(())
    }
    async fn save(
        self: Rc<Self>,
        params: api::SaveParams,
        mut results: api::SaveResults,
    ) -> capnp::Result<()> {
        let edit = Edit::decode(params.get()?.get_edit()?)?;
        complete(
            async {
                Ok(self
                    .repo()?
                    .save_identity_configuration(&self.0.token, edit)
                    .await?)
            }
            .await,
            results.get().init_result(),
        )
    }
    async fn disable(
        self: Rc<Self>,
        params: api::DisableParams,
        mut results: api::DisableResults,
    ) -> capnp::Result<()> {
        let kind = params.get()?.get_kind()?;
        complete(
            async { Ok(self.repo()?.disable_identity(&self.0.token, kind).await?) }.await,
            results.get().init_result(),
        )
    }
    async fn sign_out_provider(
        self: Rc<Self>,
        params: api::SignOutProviderParams,
        mut results: api::SignOutProviderResults,
    ) -> capnp::Result<()> {
        let kind = params.get()?.get_kind()?;
        complete(
            async { Ok(self.repo()?.sign_out_provider(&self.0.token, kind).await?) }.await,
            results.get().init_result(),
        )
    }
    async fn test_send(
        self: Rc<Self>,
        params: api::TestSendParams,
        mut results: api::TestSendResults,
    ) -> capnp::Result<()> {
        let input = params.get()?;
        let edit = Edit::decode(input.get_edit()?)?;
        let recipient = input.get_recipient()?.to_str()?.trim();
        let outcome = async {
            let config = self.repo()?.identity_test_mail(&self.0.token, edit).await?;
            let config =
                crate::mail::configuration(config, std::env::var("MAIL_URL").ok().as_deref())?;
            send_test_message(&config, recipient).await
        }
        .await;
        complete(outcome, results.get().init_result())
    }
}

async fn send_test_message(
    config: &crate::domain::MailSettings,
    recipient: &str,
) -> Result<(), Error> {
    if !crate::mail::valid_email(recipient) {
        return Err(crate::repository::Error::Invalid("Enter a valid test recipient.").into());
    }
    let message = crate::mail::build_message(
        config, recipient, "Sandstorm test email",
        "This message confirms that Sandstorm can send mail using the specified SMTP configuration.".into()
    )?;
    crate::mail::deliver(config, message).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn omitted_smtp_fields_preserve_overrides_and_empty_fields_clear_them() {
        let mut message = capnp::message::Builder::new_default();
        let mut config = message.init_root::<api::configuration::Builder>();
        let fields = read_fields(config.reborrow_as_reader()).unwrap();
        assert!(!fields.contains_key("smtpTlsMode"));
        assert!(!fields.contains_key("smtpCaPem"));
        config.set_smtp_tls_mode("");
        config.set_smtp_ca_pem("");
        let fields = read_fields(config.into_reader()).unwrap();
        assert_eq!(fields.get_str("smtpTlsMode").unwrap(), "");
        assert_eq!(fields.get_str("smtpCaPem").unwrap(), "");
    }

    #[tokio::test]
    async fn sends_the_candidate_configuration_to_a_loopback_relay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = crate::domain::MailSettings {
            hostname: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            return_address: "admin@example.org".into(),
            server_title: "Test server".into(),
            ..Default::default()
        };
        let relay = async {
            let (stream, _) = listener.accept().await.unwrap();
            let (input, mut output) = stream.into_split();
            let mut lines = BufReader::new(input).lines();
            output
                .write_all(b"220 localhost test relay\r\n")
                .await
                .unwrap();
            let mut commands = Vec::new();
            let mut body = Vec::new();
            while let Some(command) = lines.next_line().await.unwrap() {
                if command == "DATA" {
                    output.write_all(b"354 Send message\r\n").await.unwrap();
                    while let Some(line) = lines.next_line().await.unwrap() {
                        if line == "." {
                            break;
                        }
                        body.push(line);
                    }
                    output.write_all(b"250 Accepted\r\n").await.unwrap();
                    break;
                }
                commands.push(command);
                output.write_all(b"250 localhost\r\n").await.unwrap();
            }
            (commands, body.join("\n"))
        };
        let (sent, (commands, body)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(send_test_message(&settings, "receiver@example.org"), relay)
            })
            .await
            .unwrap();
        sent.unwrap();
        assert!(commands
            .iter()
            .any(|s| s.starts_with("MAIL FROM:<admin@example.org>")));
        assert!(commands
            .iter()
            .any(|s| s.starts_with("RCPT TO:<receiver@example.org>")));
        assert!(body.contains("Subject: Sandstorm test email"));
        assert!(body.contains("Sandstorm can send mail"));
    }
}
