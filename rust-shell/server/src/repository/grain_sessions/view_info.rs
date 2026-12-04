//! Bind a backend getViewInfo result to the package selection that produced it.
use super::*;
use mongodb::ClientSession;

const GRAIN_FIELDS: [&str; 4] = ["appId", "packageId", "packageSalt", "rustUpgradeGeneration"];

pub(in crate::repository) struct ViewGeneration {
    fields: Document,
    pub(super) dev: Option<Document>,
}

impl ViewGeneration {
    pub(super) fn new(grain: &Document, dev: Option<Document>) -> Self {
        let fields = GRAIN_FIELDS
            .iter()
            .filter_map(|&key| grain.get(key).map(|value| (key.to_owned(), value.clone())))
            .collect();
        Self { fields, dev }
    }

    pub(super) fn check_grain(&self, grain: &Document) -> Result<(), Error> {
        if grain.contains_key("rustPendingUpgrade")
            || GRAIN_FIELDS
                .iter()
                .any(|key| self.fields.get(*key) != grain.get(*key))
        {
            return Err(Error::GrainUnavailable);
        }
        Ok(())
    }
}

impl Repository {
    pub(super) async fn view_dev_package(
        &self,
        tx: &mut ClientSession,
        app: &str,
    ) -> Result<Option<Document>, Error> {
        // Selection is by appId. A new mount reports a previously unknown document key.
        super::super::observation::network_read("devpackages", "*");
        self.db.collection::<Document>("devpackages")
            .find_one(doc! {"appId":app})
            .sort(doc! {"_id":1})
            .projection(doc! {"rustMountId":1,"manifest.continueCommand":1,"mountProc":1,"timestamp":1,"rustViewRevision":1})
            .session(tx).await.map_err(storage_error("gateway.dev_package"))
    }

    pub(super) async fn check_view_dev_package(
        &self,
        tx: &mut ClientSession,
        generation: &ViewGeneration,
    ) -> Result<(), Error> {
        let app = generation.fields.get_str("appId").unwrap_or("");
        if self.view_dev_package(tx, app).await? != generation.dev {
            return Err(Error::GrainUnavailable);
        }
        Ok(())
    }

    pub(crate) async fn cache_view_info(
        &self,
        launch: &AppLaunch,
        info: &Document,
    ) -> Result<(), Error> {
        let mut cached = info.clone();
        cached.remove("appTitle");
        cached.remove("grainIcon");
        // The schema and its provenance must be replaced together, including
        // when an older writer replaces the entire cachedViewInfo document.
        if launch.start.generation != 0 {
            cached.insert(
                "rustActivitySchemaGeneration",
                i64::from(launch.start.generation),
            );
        }
        let mut filter = active_grain(&launch.start.grain);
        filter.extend(doc! {"userId":&launch.start.owner,"rustPendingUpgrade":{"$exists":false}});
        for key in GRAIN_FIELDS {
            filter.insert(
                key,
                match launch.view_generation.fields.get(key) {
                    Some(value) => doc! {"$eq":value},
                    None => doc! {"$exists":false},
                },
            );
        }
        // Read the dev selection and write the grain in one snapshot. An intervening
        // upgrade or newer cache write on this grain conflicts with the transaction.
        super::super::writes::retry_aborted(|| async {
            let err = |e| storage_error("grain_sessions.cache_view")(e);
            let mut tx = self.db.client().start_session().await.map_err(err)?;
            tx.start_transaction()
                .read_concern(mongodb::options::ReadConcern::snapshot())
                .await
                .map_err(err)?;
            self.check_view_dev_package(&mut tx, &launch.view_generation)
                .await?;
            let result = self
                .db
                .collection::<Document>("grains")
                .update_one(filter.clone(), doc! {"$set":{"cachedViewInfo":&cached}})
                .session(&mut tx)
                .await
                .map_err(err)?;
            if result.matched_count == 0 {
                return Err(Error::GrainUnavailable);
            }
            super::super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }
}

#[cfg(test)]
mod tests;
