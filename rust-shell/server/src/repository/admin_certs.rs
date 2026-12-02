//! The admin status query projects only public fields from certificate settings.
use super::{error::storage_error, Error, Repository};
use crate::admin_certs::Status;
use futures::TryStreamExt;
use mongodb::bson::{doc, Document};

fn read_status_setting(status: &mut Status, row: &Document) {
    let Ok(value) = row.get_document("value") else {
        return;
    };
    match row.get_str("_id").unwrap_or_default() {
        "tlsStatus" => {
            status.renewing = value.get_bool("currentlyRenewing").unwrap_or(false);
        }
        "tlsKeys" => {
            if let Some((expires, renewal)) = value
                .get_str("certChain")
                .ok()
                .and_then(|chain| crate::acme::renewal_time(chain).ok())
            {
                status.expires = expires.timestamp_millis();
                status.renew_at = renewal.timestamp_millis();
            }
        }
        "acmeAccount" => {
            status.has_account = true;
            status.directory = value.get_str("directory").unwrap_or_default().into();
            status.email = value.get_str("email").unwrap_or_default().into();
        }
        "acmeChallenge" => status.provider = value.get_str("module").unwrap_or_default().into(),
        _ => (),
    }
}

impl Repository {
    pub(crate) async fn certificate_status(&self, token: &str) -> Result<Status, Error> {
        self.admin_id(token).await?;
        let mut rows = self
            .db
            .collection::<Document>("settings")
            .find(doc! {"_id":{"$in":["tlsKeys","tlsStatus","acmeAccount","acmeChallenge"]}})
            .projection(doc! {"value.certChain":1,"value.currentlyRenewing":1,
            "value.directory":1,"value.email":1,"value.module":1})
            .await
            .map_err(storage_error("certificates.status"))?;
        let mut status = Status::default();
        while let Some(row) = rows
            .try_next()
            .await
            .map_err(storage_error("certificates.status"))?
        {
            read_status_setting(&mut status, &row);
        }
        Ok(status)
    }

    pub(crate) async fn certificate_admin(&self, token: &str) -> Result<(), Error> {
        self.admin_id(token).await.map(|_| ())
    }

    // Commit authority before handing the operation to the existing local CLI. An ACME
    // order can take minutes and must finish DNS cleanup independently of the browser.
    pub(crate) async fn authorize_certificate_job(&self, token: &str) -> Result<(), Error> {
        self.begin_admin_write(token).await?.finish(Ok(())).await
    }

    pub(crate) async fn forget_certificate_config(
        &self,
        token: &str,
        account: bool,
    ) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        if !account && crate::admin_certs::managed_domain().is_some() {
            return write
                .abort(Err(Error::Invalid("DNS is managed by Sandcats.")))
                .await;
        }
        let id = if account {
            "acmeAccount"
        } else {
            "acmeChallenge"
        };
        self.db
            .collection::<Document>("settings")
            .delete_one(doc! {"_id":id})
            .session(write.parts().0)
            .await
            .map_err(storage_error("certificates.forget"))?;
        write.finish(Ok(())).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::DateTime;

    #[test]
    fn reads_legacy_settings_and_ignores_unrelated_rows() {
        let mut status = Status::default();
        read_status_setting(
            &mut status,
            &doc! {"_id":"tlsKeys","value":{"key":"private","module":"wrong"}},
        );
        assert!(status.provider.is_empty());
        read_status_setting(
            &mut status,
            &doc! {"_id":"tlsStatus","value":{"expires":DateTime::from_millis(3000),
            "renewAt":DateTime::from_millis(2000),"currentlyRenewing":true}},
        );
        read_status_setting(
            &mut status,
            &doc! {"_id":"acmeAccount","value":{"directory":"https://ca.test/directory",
            "email":"ops@example.test","key":{"d":"private"}}},
        );
        read_status_setting(
            &mut status,
            &doc! {"_id":"acmeChallenge","value":{"module":"route53",
            "options":{"secretAccessKey":"private"}}},
        );
        assert_eq!((status.expires, status.renew_at), (0, 0));
        let active = rcgen::generate_simple_self_signed(vec!["installed.test".into()]).unwrap();
        read_status_setting(
            &mut status,
            &doc! {"_id":"tlsKeys","value":{"certChain":active.cert.pem()}},
        );
        assert!(status.expires > status.renew_at && status.renew_at > 0);
        assert!(status.renewing && status.has_account);
        assert_eq!(status.directory, "https://ca.test/directory");
        assert_eq!(status.email, "ops@example.test");
        assert_eq!(status.provider, "route53");
    }
}
