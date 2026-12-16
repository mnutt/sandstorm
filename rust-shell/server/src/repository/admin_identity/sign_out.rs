//! End local sessions for accounts that can sign in through a provider.
use super::{name, storage_error, Error, Kind, Repository};
use mongodb::bson::{doc, Document};

impl Repository {
    pub(crate) async fn sign_out_provider(&self, token: &str, kind: Kind) -> Result<(), Error> {
        let service = match kind {
            Kind::Smtp => return Err(Error::Invalid("Choose a sign-in method.")),
            Kind::EmailToken => "email",
            _ => name(kind),
        };
        super::super::writes::retry_aborted(|| self.sign_out_provider_once(token, service)).await
    }

    async fn sign_out_provider_once(&self, token: &str, service: &str) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let users = self.db.collection::<Document>("users");
        let err = |e| storage_error("admin.identity.sign_out")(e);
        let mut filter = doc! {"loginCredentials":{"$exists":false}, "type":{"$ne":"account"}};
        filter.insert(format!("services.{service}"), doc! {"$exists":true});
        let mut credentials = users
            .find(filter)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await
            .map_err(err)?;

        // Bound each $in query. Keep the whole operation in one transaction,
        // including when the administrator is among the affected accounts.
        loop {
            let mut ids = Vec::new();
            while ids.len() < 256 {
                let Some(row) = credentials.next(&mut *tx).await.transpose().map_err(err)? else {
                    break;
                };
                ids.push(
                    row.get_str("_id")
                        .map_err(|_| Error::Unavailable)?
                        .to_owned(),
                );
            }
            if ids.is_empty() {
                break;
            }
            let accounts = users
                .distinct("_id", doc! {"loginCredentials.id":{"$in":&ids}})
                .session(&mut *tx)
                .await
                .map_err(err)?;

            // Meteor keeps resume logins on both credentials and accounts.
            users
                .update_many(
                    doc! {"$or":[{"_id":{"$in":ids}},{"_id":{"$in":&accounts}}],
                    "services.resume.loginTokens.0":{"$exists":true}},
                    doc! {"$set":{"services.resume.loginTokens":[]}},
                )
                .session(&mut *tx)
                .await
                .map_err(err)?;
            if accounts.is_empty() {
                continue;
            }
            for collection in ["rustShellLinkedSessions", "rustShellLoginGrants"] {
                self.db
                    .collection::<Document>(collection)
                    .delete_many(doc! {"accountId":{"$in":&accounts}})
                    .session(&mut *tx)
                    .await
                    .map_err(err)?;
            }
            self.delete_views(tx, doc! {"userId":{"$in":accounts}})
                .await?;
        }
        write.finish(Ok(())).await
    }
}
