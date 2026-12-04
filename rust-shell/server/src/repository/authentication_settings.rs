//! Shared provider configuration for public sign-in and private account settings.
use super::{error::storage_error, Error, Repository};
use crate::read_model::LoginOptions;
use mongodb::{
    bson::{doc, Document},
    ClientSession,
};

pub(super) struct AuthenticationSettings {
    pub options: LoginOptions,
    pub ldap_email_field: String,
}
impl Repository {
    pub(super) async fn authentication_settings(
        &self,
        tx: &mut ClientSession,
        default_dev: bool,
    ) -> Result<AuthenticationSettings, Error> {
        let mut cursor = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":[
                "emailToken","devAccounts","ldap","github","google","oidc","saml","ldapEmailField"
            ]}})
            .projection(doc! {"value":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("authentication.settings"))?;
        let mut values = Document::new();
        while let Some(setting) = cursor
            .next(&mut *tx)
            .await
            .transpose()
            .map_err(storage_error("authentication.settings"))?
        {
            if let (Ok(key), Some(value)) = (setting.get_str("_id"), setting.get("value")) {
                values.insert(key, value.clone());
            }
        }
        let enabled = |key| values.get_bool(key).unwrap_or(false);
        Ok(AuthenticationSettings {
            options: LoginOptions {
                email: enabled("emailToken"),
                dev: if values.contains_key("devAccounts") {
                    enabled("devAccounts")
                } else {
                    default_dev
                },
                ldap: enabled("ldap"),
                github: enabled("github"),
                google: enabled("google"),
                oidc: enabled("oidc"),
                saml: enabled("saml"),
            },
            ldap_email_field: values.get_str("ldapEmailField").unwrap_or("mail").into(),
        })
    }
    pub async fn login_options(&self, default_dev: bool) -> Result<LoginOptions, Error> {
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("authentication.read"))?;
        Ok(self
            .authentication_settings(&mut tx, default_dev)
            .await?
            .options)
    }
}
