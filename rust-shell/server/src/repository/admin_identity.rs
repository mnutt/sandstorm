//! The existing Meteor settings and OAuth service documents are also the native login source.
use super::{error::storage_error, presentation::string, setup::Provider, Error, Repository};
use crate::{
    admin_identity::{Edit, Saved},
    domain::MailSettings,
    shell_capnp::admin_identity::Kind,
};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};
use std::time::Duration;

const KINDS: [Kind; 7] = [
    Kind::EmailToken,
    Kind::Google,
    Kind::Github,
    Kind::Ldap,
    Kind::Oidc,
    Kind::Saml,
    Kind::Smtp,
];
const LDAP: &[&str] = &[
    "ldapNamespace",
    "ldapUrl",
    "ldapBase",
    "ldapSearchUsername",
    "ldapFilter",
    "ldapSearchBindDn",
    "ldapCaCert",
    "ldapEmailField",
    "ldapNameField",
];
const SAML: &[&str] = &[
    "samlEntryPoint",
    "samlLogout",
    "samlEntityId",
    "samlPublicCert",
];
const SERVICES: &str = "meteor_accounts_loginServiceConfiguration";
fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::EmailToken => "emailToken",
        Kind::Google => "google",
        Kind::Github => "github",
        Kind::Ldap => "ldap",
        Kind::Oidc => "oidc",
        Kind::Saml => "saml",
        Kind::Smtp => "smtpConfig",
    }
}
fn text<'a>(d: &'a Document, k: &str) -> &'a str {
    d.get_str(k).unwrap_or_default()
}

#[derive(Default)]
struct Stored {
    settings: Document,
    services: Document,
    reset_from: Document,
}
impl Stored {
    fn service(&self, kind: Kind) -> Document {
        self.services
            .get_document(name(kind))
            .cloned()
            .unwrap_or_default()
    }
    fn smtp(&self) -> Document {
        self.settings
            .get_document("smtpConfig")
            .cloned()
            .unwrap_or_default()
    }
    fn password(&self, kind: Kind) -> String {
        match kind {
            Kind::Google | Kind::Github | Kind::Oidc => string(&self.service(kind), "secret"),
            Kind::Ldap => string(&self.settings, "ldapSearchBindPassword"),
            Kind::Smtp => string(&self.smtp(), "auth.pass"),
            _ => String::new(),
        }
    }
    fn public(&self, kind: Kind, host: &str) -> Saved {
        let mut fields = Document::new();
        let mut port = 25;
        let mut enabled = self.settings.get_bool(name(kind)).unwrap_or_default();
        match kind {
            Kind::Google | Kind::Github | Kind::Oidc => {
                let row = self.service(kind);
                fields.insert("clientId", text(&row, "clientId"));
                if kind == Kind::Oidc {
                    fields.insert(
                        "serverUrl",
                        row.get_str("serverUrl")
                            .unwrap_or(&string(&row, "issuer.issuer")),
                    );
                    fields.insert(
                        "clientAuthMethod",
                        row.get_str("clientAuthMethod")
                            .unwrap_or("client_secret_basic"),
                    );
                }
            }
            Kind::Ldap | Kind::Saml => {
                for &key in if kind == Kind::Ldap { LDAP } else { SAML } {
                    let default = match key {
                        "ldapSearchUsername" => "uid",
                        "ldapNameField" => "cn",
                        "ldapEmailField" => "mail",
                        "samlEntityId" => host,
                        _ => "",
                    };
                    if key == "ldapNamespace" && !text(&self.settings, "ldapUrl").is_empty() {
                        fields.insert(key, super::ldap::directory_namespace(&self.settings));
                    } else {
                        fields.insert(key, self.settings.get_str(key).unwrap_or(default));
                    }
                }
            }
            Kind::Smtp => {
                let smtp = self.smtp();
                fields.insert("hostname", text(&smtp, "hostname"));
                fields.insert("username", string(&smtp, "auth.user"));
                fields.insert("returnAddress", text(&smtp, "returnAddress"));
                fields.insert("smtpCaPem", text(&smtp, "caPem"));
                fields.insert(
                    "smtpTlsMode",
                    match smtp.get_bool("secure") {
                        Ok(true) => "implicit",
                        Ok(false) => "starttls",
                        Err(_) => "",
                    },
                );
                enabled = !text(&smtp, "hostname").is_empty();
                port = match smtp.get("port") {
                    None => 25,
                    Some(Bson::String(s)) => s.parse().unwrap_or(0),
                    n => super::app_updates::number(n)
                        .and_then(|v| u16::try_from(v).ok())
                        .unwrap_or(0),
                };
            }
            Kind::EmailToken => {}
        }
        Saved {
            kind,
            fields,
            port,
            enabled,
            has_secret: !self.password(kind).is_empty(),
            reset_from: string(&self.reset_from, name(kind)),
        }
    }

    // Pin an undisclosed credential to the destination and identity it was entered for.
    fn resolved_password(&self, edit: &Edit) -> Result<String, Error> {
        if let Some(new) = &edit.secret {
            return Ok(new.clone());
        }
        let password = self.password(edit.kind);
        if password.is_empty() {
            return Ok(password);
        }
        let old = self.public(edit.kind, "");
        let keys: &[&str] = match edit.kind {
            Kind::Smtp => &["hostname", "username"],
            Kind::Ldap => &["ldapUrl", "ldapSearchBindDn", "ldapCaCert"],
            Kind::Oidc => &["serverUrl", "clientId"],
            Kind::Google | Kind::Github => &["clientId"],
            _ => &[],
        };
        if keys
            .iter()
            .any(|k| text(&edit.fields, k) != text(&old.fields, k))
            || (edit.kind == Kind::Smtp
                && (edit.port != old.port
                    || ["smtpTlsMode", "smtpCaPem"].iter().any(|key| {
                        edit.fields.contains_key(*key)
                            && text(&edit.fields, key) != text(&old.fields, key)
                    })))
        {
            return Err(Error::Invalid(
                "Enter the password or client secret again for the changed connection.",
            ));
        }
        Ok(password)
    }
    fn mail(&self, edit: &Edit) -> Result<(MailSettings, Document), Error> {
        if edit.kind != Kind::Smtp {
            return Err(Error::Invalid("Select an SMTP configuration."));
        }
        let smtp = self.smtp();
        let secure = match edit.fields.get_str("smtpTlsMode").ok() {
            Some("implicit") => Some(true),
            Some("starttls") => Some(false),
            Some("") => None,
            None => smtp.get_bool("secure").ok(),
            _ => return Err(Error::Invalid("Select a supported SMTP connection mode.")),
        };
        let config = MailSettings {
            secure,
            ca_pem: edit
                .fields
                .get_str("smtpCaPem")
                .unwrap_or_else(|_| smtp.get_str("caPem").unwrap_or_default())
                .to_owned(),
            hostname: string(&edit.fields, "hostname"),
            port: edit.port,
            username: string(&edit.fields, "username"),
            password: self.resolved_password(edit)?,
            return_address: string(&edit.fields, "returnAddress"),
            server_title: string(&self.settings, "serverTitle"),
        };
        let (_, settings, _) = Provider::Email {
            secure: config.secure,
            ca_pem: Some(config.ca_pem.clone()),
            hostname: config.hostname.clone(),
            port: config.port,
            username: config.username.clone(),
            password: config.password.clone(),
            sender: config.return_address.clone(),
        }
        .configuration()?;
        Ok((config, settings))
    }
}

impl Repository {
    async fn identity_documents(&self, tx: &mut ClientSession) -> Result<Stored, Error> {
        let mut result = Stored::default();
        let mut keys: Vec<_> = KINDS.into_iter().map(name).collect();
        keys.extend(LDAP);
        keys.extend(SAML);
        keys.extend(["ldapSearchBindPassword", "serverTitle"]);
        let mut settings = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":keys}})
            .projection(doc! {"value":1,"automaticallyReset.baseUrlChangedFrom":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("admin.identity.settings"))?;
        while let Some(row) = settings
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("admin.identity.settings"))?
        {
            let key = text(&row, "_id");
            if let Some(value) = row.get("value") {
                result.settings.insert(key, value.clone());
            }
            result
                .reset_from
                .insert(key, string(&row, "automaticallyReset.baseUrlChangedFrom"));
        }
        let mut services=self.db.collection::<Document>(SERVICES).find(doc!{"service":{"$in":["google","github","oidc"]}})
            .projection(doc!{"service":1,"clientId":1,"secret":1,"serverUrl":1,"issuer":1,"clientAuthMethod":1,"requestPermissions":1})
            .session(&mut *tx).await.map_err(storage_error("admin.identity.oauth"))?;
        while let Some(row) = services
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("admin.identity.oauth"))?
        {
            result.services.insert(string(&row, "service"), row);
        }
        Ok(result)
    }
    pub(crate) async fn identity_state(&self, token: &str) -> Result<(String, Vec<Saved>), Error> {
        self.admin_id(token).await?;
        let mut session = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("admin.identity.read"))?;
        let stored = self.identity_documents(&mut session).await?;
        self.admin_id(token).await?;
        let entries = KINDS
            .into_iter()
            .map(|kind| stored.public(kind, self.main_url.host_str().unwrap_or_default()))
            .collect();
        Ok((self.main_url.as_str().trim_end_matches('/').into(), entries))
    }
    pub(crate) async fn disable_identity(&self, token: &str, kind: Kind) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let mut update = if kind == Kind::Smtp {
            doc! {"$set":{"value.hostname":""}}
        } else {
            doc! {"$set":{"value":false}}
        };
        if kind == Kind::Ldap {
            update.insert("$inc", doc! {"ldapConfigGeneration":1});
        }
        let outcome = self
            .db
            .collection::<Document>("settings")
            .update_one(doc! {"_id":name(kind)}, update)
            .upsert(kind != Kind::Smtp)
            .session(tx)
            .await
            .map(|_| ())
            .map_err(storage_error("admin.identity.disable"));
        write.finish(outcome).await
    }
    pub(crate) async fn identity_test_mail(
        &self,
        token: &str,
        edit: Edit,
    ) -> Result<MailSettings, Error> {
        let mut write = self.begin_admin_write(token).await?;
        let outcome = self
            .identity_documents(write.parts().0)
            .await
            .and_then(|stored| stored.mail(&edit).map(|(mail, _)| mail));
        write.finish(outcome).await
    }
    pub(crate) async fn save_identity_configuration(
        &self,
        token: &str,
        edit: Edit,
    ) -> Result<(), Error> {
        // Discovery may require network I/O. Perform it before the transaction and verify
        // the metadata against the requested issuer again when assembling the write.
        let metadata = if edit.kind == Kind::Oidc {
            self.admin_id(token).await?;
            let old = self
                .db
                .collection::<Document>(SERVICES)
                .find_one(doc! {"service":"oidc"})
                .projection(doc! {"serverUrl":1,"issuer.issuer":1})
                .await
                .map_err(storage_error("admin.identity.issuer"))?
                .unwrap_or_default();
            let url = text(&edit.fields, "serverUrl");
            if !edit.refresh_discovery
                && old.get_document("issuer").is_ok()
                && old
                    .get_str("serverUrl")
                    .unwrap_or(&string(&old, "issuer.issuer"))
                    == url
            {
                None
            } else {
                Some(discover_identity(url).await?)
            }
        } else {
            None
        };
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let outcome = async {
            let stored = self.identity_documents(tx).await?;
            let (settings, service) = stored.changes(&edit, metadata)?;
            self.ldap_settings_edited(tx, &settings).await?;
            if let Some(row) = service {
                self.db
                    .collection::<Document>(SERVICES)
                    .update_one(doc! {"service":name(edit.kind)}, doc! {"$set":row})
                    .upsert(true)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.identity.save_oauth"))?;
            }
            for (key, value) in settings {
                let mut update = doc! {"$set":{"value":value}};
                if key == name(edit.kind) {
                    update.insert("$unset", doc! {"automaticallyReset":""});
                }
                self.db
                    .collection::<Document>("settings")
                    .update_one(doc! {"_id":key}, update)
                    .upsert(true)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("admin.identity.save"))?;
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }
}

async fn discover_identity(issuer: &str) -> Result<Document, Error> {
    let bad =
        || Error::Invalid("Could not discover a valid OpenID Connect provider at this issuer URL.");
    let mut url = reqwest::Url::parse(issuer).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return Err(bad());
    }
    url.path_segments_mut()
        .map_err(|_| bad())?
        .pop_if_empty()
        .extend([".well-known", "openid-configuration"]);
    // Use the same redirect policy as the native OAuth client. An administrator
    // may configure an issuer on the server’s internal network.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| bad())?;
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|_| bad())?;
    if !response.status().is_success() {
        return Err(bad());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| bad())? {
        if body.len() + chunk.len() > 512 * 1024 {
            return Err(bad());
        }
        body.extend_from_slice(&chunk);
    }
    let metadata: Document = serde_json::from_slice(&body).map_err(|_| bad())?;
    if text(&metadata, "issuer") != issuer {
        return Err(bad());
    }
    Ok(metadata)
}

impl Stored {
    fn changes(
        &self,
        edit: &Edit,
        discovery: Option<Document>,
    ) -> Result<(Document, Option<Document>), Error> {
        let field = |key| string(&edit.fields, key);
        let mut settings = Document::new();
        let mut service = None;
        match edit.kind {
            Kind::EmailToken => {}
            Kind::Smtp => {
                let (_, settings) = self.mail(edit)?;
                return Ok((settings, None));
            }
            Kind::Ldap => {
                let (_, mut values, _) = Provider::Ldap {
                    url: field("ldapUrl"),
                    base: field("ldapBase"),
                    attribute: field("ldapSearchUsername"),
                    bind_dn: field("ldapSearchBindDn"),
                    password: self.resolved_password(edit)?,
                    ca: field("ldapCaCert"),
                }
                .configuration()?;
                let namespace = match text(&edit.fields, "ldapNamespace") {
                    "" if !text(&self.settings, "ldapUrl").is_empty() => {
                        super::ldap::directory_namespace(&self.settings)
                    }
                    "" => super::ldap::directory_namespace(&values),
                    explicit => explicit.to_owned(),
                };
                if namespace.len() > 256 || namespace.chars().any(char::is_control) {
                    return Err(Error::Invalid("Invalid LDAP identity namespace."));
                }
                values.insert("ldapNamespace", namespace);
                for key in ["ldapNameField", "ldapEmailField"] {
                    let value = text(&edit.fields, key);
                    if value.is_empty()
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-;".contains(&b))
                    {
                        return Err(Error::Invalid(
                            "Enter valid LDAP name and email attributes.",
                        ));
                    }
                    values.insert(key, value);
                }
                let filter = text(&edit.fields, "ldapFilter");
                if !filter.is_empty() && ldap3::parse_filter(filter).is_err() {
                    return Err(Error::Invalid("Enter a valid LDAP search filter."));
                }
                let ca = text(&edit.fields, "ldapCaCert");
                if !ca.is_empty() {
                    use rustls::{
                        pki_types::{pem::PemObject, CertificateDer},
                        RootCertStore,
                    };
                    let bad = || Error::Invalid("Enter a valid PEM LDAP CA certificate.");
                    let mut roots = RootCertStore::empty();
                    for cert in CertificateDer::pem_slice_iter(ca.as_bytes()) {
                        roots.add(cert.map_err(|_| bad())?).map_err(|_| bad())?;
                    }
                    if roots.is_empty() {
                        return Err(bad());
                    }
                }
                values.insert("ldapFilter", filter);
                settings = values;
            }
            Kind::Saml => {
                let mut certificate = field("samlPublicCert");
                saml_rs::crypto::keys::load_certificate(&certificate).map_err(|_| {
                    Error::Invalid("Enter the identity provider's X.509 signing certificate.")
                })?;
                // Existing SAML configurations also accept the bare base64 from IdP metadata.
                if !certificate.contains("-----BEGIN CERTIFICATE-----") {
                    certificate = format!(
                        "-----BEGIN CERTIFICATE-----\n{certificate}\n-----END CERTIFICATE-----\n"
                    );
                }
                let (_, values, _) = Provider::Saml {
                    endpoint: field("samlEntryPoint"),
                    certificate,
                    entity_id: field("samlEntityId"),
                }
                .configuration()?;
                let endpoint = reqwest::Url::parse(text(&edit.fields, "samlEntryPoint"))
                    .map_err(|_| Error::Invalid("Enter the SAML sign-in URL."))?;
                if endpoint.query_pairs().any(|(k, _)| k == "SAMLRequest") {
                    return Err(Error::Invalid(
                        "Enter the SAML sign-in URL without a SAML request.",
                    ));
                }
                let logout = text(&edit.fields, "samlLogout");
                if !logout.is_empty() {
                    super::saml_slo::endpoint(logout)?;
                }
                settings = values;
                settings.insert("samlEntityId", field("samlEntityId"));
                settings.insert("samlLogout", logout);
            }
            Kind::Google | Kind::Github => {
                let client_id = field("clientId");
                let secret = self.resolved_password(edit)?;
                let provider = if edit.kind == Kind::Google {
                    Provider::Google { client_id, secret }
                } else {
                    Provider::Github { client_id, secret }
                };
                service = provider.configuration()?.2;
            }
            Kind::Oidc => {
                let bad = || {
                    Error::Invalid("Enter a valid OpenID Connect issuer and client configuration.")
                };
                let old = self.service(Kind::Oidc);
                if let Some(metadata) = &discovery {
                    if edit.secret.is_none()
                        && text(&edit.fields, "clientAuthMethod") != "none"
                        && !text(&old, "secret").is_empty()
                        && text(metadata, "token_endpoint") != string(&old, "issuer.token_endpoint")
                    {
                        return Err(Error::Invalid(
                            "Enter the client secret again for the changed token endpoint.",
                        ));
                    }
                }
                let metadata = discovery
                    .or_else(|| old.get_document("issuer").ok().cloned())
                    .ok_or_else(bad)?;
                let issuer = text(&edit.fields, "serverUrl");
                if text(&metadata, "issuer") != issuer
                    || !metadata
                        .get_array("response_types_supported")
                        .is_ok_and(|types| types.iter().any(|v| v.as_str() == Some("code")))
                {
                    return Err(bad());
                }
                use crate::oidc::{ClientAuthentication, Configuration};
                let method = text(&edit.fields, "clientAuthMethod");
                let authentication = match method {
                    "client_secret_basic" => ClientAuthentication::Basic,
                    "client_secret_post" => ClientAuthentication::Post,
                    "none" => ClientAuthentication::None,
                    _ => return Err(bad()),
                };
                let scopes = match old.get("requestPermissions") {
                    None => vec!["openid".into(), "profile".into(), "email".into()],
                    Some(Bson::Array(items)) => items
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned).ok_or_else(bad))
                        .collect::<Result<Vec<_>, _>>()?,
                    _ => return Err(bad()),
                };
                let config = Configuration {
                    metadata: serde_json::from_value(
                        serde_json::to_value(&metadata).map_err(|_| bad())?,
                    )
                    .map_err(|_| bad())?,
                    authentication,
                    scopes,
                };
                config.validate().map_err(|_| bad())?;
                let secret = if authentication == ClientAuthentication::None {
                    String::new()
                } else {
                    self.resolved_password(edit)?
                };
                let client = text(&edit.fields, "clientId");
                if client.is_empty()
                    || (authentication != ClientAuthentication::None && secret.is_empty())
                {
                    return Err(bad());
                }
                service = Some(
                    doc! {"clientId":client,"secret":secret,"issuer":metadata,"serverUrl":issuer,"clientAuthMethod":method},
                );
            }
        }
        if let Some(row) = &mut service {
            row.insert("loginStyle", "redirect");
        }
        settings.insert(name(edit.kind), true);
        Ok((settings, service))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(saved: Saved) -> Edit {
        Edit {
            kind: saved.kind,
            fields: saved.fields,
            port: saved.port,
            secret: None,
            refresh_discovery: false,
        }
    }

    #[test]
    fn persisted_settings_round_trip_without_returning_passwords() {
        let stored = Stored {
            settings: doc! {"emailToken":true,"ldapSearchBindPassword":"ldap-secret","smtpConfig":{
            "hostname":"relay.example","port":"587","auth":{"user":"mailer","pass":"smtp-secret"},"returnAddress":"support@example.org"}},
            services: doc! {"google":{"clientId":"client","secret":"oauth-secret"}},
            reset_from: doc! {"google":"https://previous.example"},
        };
        for kind in [Kind::Smtp, Kind::Ldap, Kind::Google] {
            let public = stored.public(kind, "sandstorm.example");
            assert!(public.has_secret);
            let secret = stored.password(kind);
            assert!(!public.fields.to_string().contains(&secret));
        }
        let google = stored.public(Kind::Google, "");
        assert_eq!(google.reset_from, "https://previous.example");
        assert!(!google.enabled);
        let (flags, row) = stored.changes(&edit(google), None).unwrap();
        assert_eq!(flags, doc! {"google":true});
        assert_eq!(
            row.unwrap(),
            doc! {"clientId":"client","secret":"oauth-secret","loginStyle":"redirect"}
        );
        let smtp = edit(stored.public(Kind::Smtp, ""));
        let (test_mail, _) = stored.mail(&smtp).unwrap();
        assert_eq!(test_mail.port, 587);
        assert_eq!(test_mail.password, "smtp-secret");
        let (changes, _) = stored.changes(&smtp, None).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(string(&changes, "smtpConfig.auth.pass"), "smtp-secret");
        assert!(stored.public(Kind::EmailToken, "").enabled);
    }

    #[test]
    fn test_send_cannot_redirect_a_saved_password_and_edits_can_clear_it() {
        let stored = Stored {
            settings: doc! {"smtpConfig":{"hostname":"relay.example","auth":{"user":"mailer","pass":"saved"},"returnAddress":"admin@example.org"}},
            ..Default::default()
        };
        let mut draft = edit(stored.public(Kind::Smtp, ""));
        draft.fields.insert("hostname", "other.example");
        assert!(stored.mail(&draft).is_err());
        draft.secret = Some("new".into());
        assert_eq!(stored.mail(&draft).unwrap().0.password, "new");
        assert_eq!(stored.password(Kind::Smtp), "saved");
        draft.fields.insert("username", "");
        draft.secret = Some(String::new());
        assert_eq!(
            string(
                &stored.changes(&draft, None).unwrap().0,
                "smtpConfig.auth.pass"
            ),
            ""
        );
        draft.port = 0;
        assert!(stored.mail(&draft).is_err());
    }

    #[test]
    fn smtp_edits_retain_explicit_transport_and_preserve_an_older_client_save() {
        let stored = Stored {
            settings: doc! {"smtpConfig":{"hostname":"relay.example","port":2465,"secure":true,
            "auth":{"user":"mailer","pass":"saved"},"returnAddress":"admin@example.org"}},
            ..Default::default()
        };
        let mut draft = edit(stored.public(Kind::Smtp, ""));
        assert_eq!(text(&draft.fields, "smtpTlsMode"), "implicit");
        draft.fields.remove("smtpTlsMode");
        draft.fields.remove("smtpCaPem");
        let (relay, settings) = stored.mail(&draft).unwrap();
        assert_eq!(relay.secure, Some(true));
        assert!(settings
            .get_document("smtpConfig")
            .unwrap()
            .get_bool("secure")
            .unwrap());
        draft.fields.insert("smtpTlsMode", "starttls");
        assert!(stored.mail(&draft).is_err());
        draft.secret = Some("new".into());
        assert_eq!(stored.mail(&draft).unwrap().0.secure, Some(false));
        draft.fields.insert("smtpCaPem", "not a certificate");
        assert!(stored.mail(&draft).is_err());
    }

    #[test]
    fn ldap_accepts_optional_fields_and_rejects_invalid_changes() {
        let stored = Stored {
            settings: doc! {"ldapUrl":"ldaps://ldap.example","ldapSearchBindDn":"cn=admin","ldapBase":"dc=example","ldapSearchBindPassword":"saved"},
            ..Default::default()
        };
        let mut draft = edit(stored.public(Kind::Ldap, ""));
        draft
            .fields
            .insert("ldapFilter", "(department=engineering)");
        draft.fields.insert("ldapEmailField", "userPrincipalName");
        let (fields, _) = stored.changes(&draft, None).unwrap();
        assert_eq!(text(&fields, "ldapEmailField"), "userPrincipalName");
        assert_eq!(text(&fields, "ldapSearchBindPassword"), "saved");
        assert_eq!(text(&fields, "ldapSearchUsername"), "uid");
        assert_eq!(text(&fields, "ldapFilter"), "(department=engineering)");
        draft.fields.insert("ldapCaCert", "invalid");
        assert!(stored.changes(&draft, None).is_err());
        draft.fields.insert("ldapCaCert", "");
        draft.fields.insert("ldapFilter", "(");
        assert!(stored.changes(&draft, None).is_err());
    }

    #[test]
    fn saml_and_github_preserve_the_fields_used_by_native_login() {
        let stored = Stored::default();
        let mut saml = edit(stored.public(Kind::Saml, "sandstorm.example"));
        let cert = rcgen::generate_simple_self_signed(vec!["identity.example".into()])
            .unwrap()
            .cert
            .pem();
        saml.fields.insert("samlPublicCert", &cert);
        saml.fields
            .insert("samlEntryPoint", "https://identity.example/login");
        saml.fields
            .insert("samlLogout", "https://identity.example/logout");
        let (settings, service) = stored.changes(&saml, None).unwrap();
        assert!(service.is_none());
        assert!(settings.get_bool("saml").unwrap());
        assert_eq!(text(&settings, "samlPublicCert"), cert);
        assert_eq!(text(&settings, "samlEntityId"), "sandstorm.example");
        saml.fields
            .insert("samlLogout", "http://identity.example/logout");
        assert!(stored.changes(&saml, None).is_err());

        let mut github = edit(stored.public(Kind::Github, ""));
        github.fields.insert("clientId", "client");
        assert!(stored.changes(&github, None).is_err());
        github.secret = Some("secret".into());
        let (flags, service) = stored.changes(&github, None).unwrap();
        assert_eq!(flags, doc! {"github":true});
        assert_eq!(text(&service.unwrap(), "clientId"), "client");
        assert_eq!(
            stored
                .changes(&edit(stored.public(Kind::EmailToken, "")), None)
                .unwrap()
                .0,
            doc! {"emailToken":true}
        );
    }

    #[tokio::test]
    async fn discovers_a_path_based_issuer_without_credentials_or_redirects() {
        use axum::{routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let issuer = format!("{origin}/issuer");
        let metadata = serde_json::json!({"issuer":issuer});
        let app = Router::new()
            .route(
                "/issuer/.well-known/openid-configuration",
                get(move || async { Json(metadata) }),
            )
            .route(
                "/other/.well-known/openid-configuration",
                get(|| async {
                    axum::response::Redirect::temporary("/issuer/.well-known/openid-configuration")
                }),
            );
        let task = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
        assert_eq!(
            text(&discover_identity(&issuer).await.unwrap(), "issuer"),
            issuer
        );
        assert!(discover_identity(&format!("{origin}/other")).await.is_err());
        task.abort();
    }

    #[test]
    fn setup_oidc_metadata_remains_usable_with_each_client_authentication_method() {
        let issuer = "https://id.example";
        let metadata = doc! {"issuer":issuer,"authorization_endpoint":"https://id.example/auth",
        "token_endpoint":"https://id.example/token","userinfo_endpoint":"https://id.example/user",
        "jwks_uri":"https://id.example/keys","response_types_supported":["code"],
        "subject_types_supported":["public"],"id_token_signing_alg_values_supported":["RS256"]};
        let stored = Stored {
            services: doc! {"oidc":{"issuer":metadata,"secret":"saved","clientId":"client"}},
            ..Default::default()
        };
        let mut draft = edit(stored.public(Kind::Oidc, ""));
        assert_eq!(text(&draft.fields, "serverUrl"), issuer);
        for method in ["none", "client_secret_basic", "client_secret_post"] {
            draft.fields.insert("clientAuthMethod", method);
            let (_, row) = stored.changes(&draft, None).unwrap();
            let row = row.unwrap();
            assert_eq!(
                text(&row, "secret"),
                if method == "none" { "" } else { "saved" }
            );
            assert_eq!(text(&row, "clientAuthMethod"), method);
        }
        let old_service = stored.service(Kind::Oidc);
        let mut changed = old_service.get_document("issuer").unwrap().clone();
        changed.insert("token_endpoint", "https://new.example/token");
        assert!(stored.changes(&draft, Some(changed.clone())).is_err());
        draft.secret = Some("replacement".into());
        assert!(stored.changes(&draft, Some(changed)).is_ok());
        draft
            .fields
            .insert("serverUrl", "https://different.example");
        assert!(stored.changes(&draft, None).is_err());
    }
}
