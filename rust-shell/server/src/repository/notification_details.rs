//! Notice IDs select owned records; they never confer administrator authority.
use super::error::storage_error;
use super::{
    presentation::{at, date, string, truth},
    unavailable, Error, Repository,
};
use crate::read_model::{NotificationDetails, ReferralPerson, Statistics};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};

#[derive(PartialEq)]
enum Kind {
    Statistics,
    Referrals,
    Identity,
}
fn kind(notice: &Document) -> Result<Kind, Error> {
    if !truth(notice.get("grainId")) && !truth(notice.get("appUpdates")) {
        if truth(notice.get("admin")) {
            if string(notice, "admin.type") == "reportStats" {
                return Ok(Kind::Statistics);
            }
        } else if truth(notice.get("referral")) {
            return Ok(Kind::Referrals);
        } else if truth(notice.get("identityChanges")) {
            return Ok(Kind::Identity);
        }
    }
    Err(Error::Invalid("This notification has no native action."))
}
fn admin(user: &Document) -> Result<(), Error> {
    if truth(user.get("isAdmin")) {
        Ok(())
    } else {
        Err(Error::AdminRequired)
    }
}
// Meteor JSON.stringify turns BSON dates into ISO strings, not Extended JSON.
fn sample_json(value: Bson) -> Result<serde_json::Value, Error> {
    Ok(match value {
        Bson::DateTime(_) => date(Some(&value)).into(),
        Bson::Document(doc) => doc
            .into_iter()
            .map(|(k, v)| Ok((k, sample_json(v)?)))
            .collect::<Result<serde_json::Map<_, _>, Error>>()?
            .into(),
        Bson::Array(items) => items
            .into_iter()
            .map(sample_json)
            .collect::<Result<Vec<_>, _>>()?
            .into(),
        Bson::String(value) => value.into(),
        Bson::Boolean(value) => value.into(),
        Bson::Int32(value) => value.into(),
        Bson::Int64(value) => value.into(),
        Bson::Double(value) => value.into(),
        Bson::Null => serde_json::Value::Null,
        _ => return Err(unavailable()),
    })
}
impl Repository {
    async fn statistics_sample(&self) -> Result<String, Error> {
        let latest = self
            .db
            .collection::<Document>("activityStats")
            .find_one(doc! {})
            .sort(doc! {"timestamp":-1})
            .projection(doc! {"_id":0})
            .await
            .map_err(storage_error("notification_details.statistics_sample"))?;
        latest
            .map(|doc| {
                serde_json::to_string_pretty(&sample_json(Bson::Document(doc))?)
                    .map_err(|_| unavailable())
            })
            .transpose()
            .map(|value| value.unwrap_or_default())
    }
    pub async fn notification_details(
        &self,
        token: &str,
        key: &str,
    ) -> Result<NotificationDetails, Error> {
        let account = self.authorize(token).await?;
        let notice = self
            .find(
                "notifications",
                doc! {"_id":key,"userId":&account.account_id},
            )
            .await?
            .ok_or(Error::NotFound)?;
        let notice_kind = kind(&notice)?;
        let result = match notice_kind {
            Kind::Identity => NotificationDetails::Identity,
            Kind::Statistics => {
                admin(&account.user)?;
                let preference = self.find("settings", doc! {"_id":"reportStats"}).await?;
                let enabled = preference.and_then(|v| v.get_bool("value").ok());
                NotificationDetails::Statistics {
                    enabled,
                    sample: self.statistics_sample().await?,
                }
            }
            Kind::Referrals => {
                let users = self.db.collection::<Document>("users");
                let ids = at(&account.user, "referredAccountIds")
                    .and_then(Bson::as_array)
                    .cloned()
                    .unwrap_or_default();
                let pending = users.find(doc! {"referredBy":&account.account_id,"referredByComplete":{"$exists":false},
                    "type":"account","profile.name":{"$exists":true}})
                    .projection(doc! {"profile":1}).sort(doc! {"profile.name":1,"_id":1})
                    .await.map_err(storage_error("notification_details.notification_details"))?.try_collect::<Vec<_>>().await.map_err(storage_error("notification_details.notification_details"))?;
                let completed = users
                    .find(doc! {"_id":{"$in":ids}})
                    .projection(doc! {"profile":1})
                    .sort(doc! {"profile.name":1,"_id":1})
                    .await
                    .map_err(storage_error("notification_details.notification_details"))?
                    .try_collect::<Vec<_>>()
                    .await
                    .map_err(storage_error("notification_details.notification_details"))?;
                let people = |rows: Vec<Document>| {
                    rows.into_iter()
                        .map(|row| {
                            let name = string(&row, "profile.name");
                            ReferralPerson {
                                name: if name.is_empty() {
                                    "Unnamed account".into()
                                } else {
                                    name
                                },
                                picture_url: self.picture(&row),
                            }
                        })
                        .collect()
                };
                NotificationDetails::Referrals {
                    enabled: self.referrals_enabled,
                    pending: people(pending),
                    completed: people(completed),
                }
            }
        };
        let current = self.authorize(token).await?;
        if notice_kind == Kind::Statistics {
            admin(&current.user)?;
        }
        Ok(result)
    }
    pub async fn set_statistics_reporting(
        &self,
        token: &str,
        key: &str,
        enabled: bool,
    ) -> Result<Statistics, Error> {
        let mut write = self.begin_write(token).await?;
        let (transaction, account) = write.parts();
        let outcome = async {
            let notices = self.db.collection::<Document>("notifications");
            let notice = notices
                .find_one(doc! {"_id":key,"userId":&account.account_id})
                .session(&mut *transaction)
                .await
                .map_err(storage_error(
                    "notification_details.set_statistics_reporting",
                ))?
                .ok_or(Error::NotFound)?;
            if kind(&notice)? != Kind::Statistics {
                return Err(Error::Invalid(
                    "This notification cannot change reporting preferences.",
                ));
            }
            admin(&account.user)?;
            self.db
                .collection::<Document>("settings")
                .update_one(doc! {"_id":"reportStats"}, doc! {"$set":{"value":enabled}})
                .upsert(true)
                .session(&mut *transaction)
                .await
                .map_err(storage_error(
                    "notification_details.set_statistics_reporting",
                ))?;
            // Same global notice cleanup as the admin UI, atomic with the preference.
            notices
                .delete_many(doc! {"admin.type":"reportStats"})
                .session(&mut *transaction)
                .await
                .map_err(storage_error(
                    "notification_details.set_statistics_reporting",
                ))?;
            let sample = self.statistics_sample().await?;
            // The account write also conflicts with concurrent administrator demotion.

            Ok(Statistics {
                enabled: Some(enabled),
                sample,
            })
        }
        .await;
        write.finish(outcome).await
    }
}
