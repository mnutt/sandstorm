//! Project only the durable fields needed to dispatch file cleanup.
use super::{
    cleanup_backend_id, installation_upgrade::upgrade_generation,
    package_cleanup::deletion_candidates, storage_error, CleanupPage, Error, Repository,
    UpgradeShutdown,
};
use crate::domain::PendingGrainDeletion;
use mongodb::{
    bson::{doc, Document},
    options::IndexOptions,
    IndexModel,
};

const GRAIN_JOBS: &str = "rustShellPendingGrainDeletes";

const UPGRADE_INDEX: &str = "rust_cleanup_upgrade";
const RECOUNT_INDEX: &str = "rust_cleanup_recount";
const PACKAGE_INDEX: &str = "rust_cleanup_package";
const GRAIN_INDEX: &str = "rust_cleanup_grain";

impl Repository {
    pub(super) async fn ensure_file_cleanup_indexes(&self) -> Result<(), Error> {
        for (collection, name, keys, filter) in [
            (
                "grains",
                UPGRADE_INDEX,
                doc! {"rustPendingUpgrade":1,"_id":1},
                doc! {"rustPendingUpgrade":true},
            ),
            (
                "users",
                RECOUNT_INDEX,
                doc! {"rustShellStoragePending":1,"_id":1},
                doc! {"rustShellStoragePending":true},
            ),
            (
                "packages",
                PACKAGE_INDEX,
                doc! {"_id":1,"status":1},
                deletion_candidates(),
            ),
        ] {
            self.db
                .collection::<Document>(collection)
                .create_index(
                    IndexModel::builder()
                        .keys(keys)
                        .options(
                            IndexOptions::builder()
                                .name(name.to_owned())
                                .partial_filter_expression(filter)
                                .build(),
                        )
                        .build(),
                )
                .await
                .map_err(storage_error("indexes.file_cleanup"))?;
        }
        self.db
            .collection::<Document>(GRAIN_JOBS)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"creating":1,"_id":1})
                    .options(IndexOptions::builder().name(GRAIN_INDEX.to_owned()).build())
                    .build(),
            )
            .await
            .map_err(storage_error("indexes.file_cleanup"))?;
        Ok(())
    }

    pub(crate) async fn upgrade_shutdown_page(
        &self,
        after: Option<&str>,
    ) -> Result<CleanupPage<UpgradeShutdown>, Error> {
        Ok(self
            .indexed_cleanup_page(
                "grains",
                doc! {"rustPendingUpgrade":true},
                doc! {"rustPendingUpgrade":1,"rustUpgradeGeneration":1},
                after,
                Some(UPGRADE_INDEX),
            )
            .await?
            .filter_map(|row| {
                let grain = row.get_str("_id").ok()?;
                if !row.get_bool("rustPendingUpgrade").ok()?
                    || !cleanup_backend_id(grain)
                    || !row.contains_key("rustUpgradeGeneration")
                {
                    return None;
                }
                Some(UpgradeShutdown {
                    grain: grain.into(),
                    generation: upgrade_generation(&row).ok()?,
                })
            }))
    }

    pub(crate) async fn storage_recount_page(
        &self,
        after: Option<&str>,
        maintenance: bool,
    ) -> Result<CleanupPage<String>, Error> {
        let page = if maintenance {
            self.cleanup_page(
                "rustShellMaintenance",
                doc! {"_id":{"$regex":"^storage:"}},
                doc! {"storageOwner":1},
                after,
            )
            .await?
        } else {
            self.indexed_cleanup_page(
                "users",
                doc! {"rustShellStoragePending":true},
                doc! {"rustShellStoragePending":1},
                after,
                Some(RECOUNT_INDEX),
            )
            .await?
        };
        Ok(page.filter_map(|row| {
            let id = row.get_str("_id").ok()?;
            let owner = if maintenance {
                let owner = row.get_str("storageOwner").ok()?;
                if id.strip_prefix("storage:") != Some(owner) {
                    return None;
                }
                owner
            } else {
                if !row.get_bool("rustShellStoragePending").ok()? {
                    return None;
                }
                id
            };
            (!owner.is_empty() && !owner.contains('\0')).then(|| owner.to_owned())
        }))
    }

    async fn grain_jobs_page(
        &self,
        filter: Document,
        after: Option<&str>,
    ) -> Result<CleanupPage<PendingGrainDeletion>, Error> {
        Ok(self
            .indexed_cleanup_page(
                GRAIN_JOBS,
                filter,
                doc! {"ownerId":1,"created":1,"creating":1},
                after,
                Some(GRAIN_INDEX),
            )
            .await?
            .filter_map(|row| {
                let grain = row.get_str("_id").ok()?;
                let owner = row.get_str("ownerId").ok()?;
                row.get_datetime("created").ok()?;
                if row.contains_key("creating") {
                    row.get_bool("creating").ok()?;
                }
                if !cleanup_backend_id(grain) || owner.is_empty() || owner.contains('\0') {
                    return None;
                }
                Some(PendingGrainDeletion {
                    grain_id: grain.into(),
                    owner_id: owner.into(),
                })
            }))
    }

    pub(crate) async fn grain_creation_page(
        &self,
        after: Option<&str>,
    ) -> Result<CleanupPage<PendingGrainDeletion>, Error> {
        self.grain_jobs_page(doc! {"creating":true}, after).await
    }

    pub(crate) async fn grain_deletion_page(
        &self,
        after: Option<&str>,
    ) -> Result<CleanupPage<PendingGrainDeletion>, Error> {
        self.grain_jobs_page(doc! {"creating":{"$in":[null,false]}}, after)
            .await
    }

    pub(crate) async fn package_cleanup_page(
        &self,
        after: Option<&str>,
    ) -> Result<CleanupPage<String>, Error> {
        Ok(self
            .indexed_cleanup_page(
                "packages",
                deletion_candidates(),
                doc! {"status":1,"shouldCleanup":1,"rustShellUploadCleanup":1},
                after,
                Some(PACKAGE_INDEX),
            )
            .await?
            .filter_map(|row| {
                let package = row.get_str("_id").ok()?;
                let eligible = match row.get_str("status").ok()? {
                    "delete" => true,
                    "ready" => row.get_bool("shouldCleanup").ok()?,
                    "failed" => row.get_bool("rustShellUploadCleanup").ok()?,
                    _ => false,
                };
                (eligible && cleanup_backend_id(package)).then(|| package.to_owned())
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{test_replica::fixture, CLEANUP_PAGE_SIZE};
    use mongodb::bson::DateTime;

    #[tokio::test]
    #[ignore = "owns an isolated Mongo replica set"]
    async fn file_cleanup_pages_pass_malformed_jobs_and_avoid_dormant_packages() {
        let (_dir, _db, repo) = fixture().await;
        let queue = repo.db.collection::<Document>(GRAIN_JOBS);
        let now = DateTime::now();
        queue
            .insert_many((0..CLEANUP_PAGE_SIZE).map(|i| {
                doc! {"_id":format!("invalid-{i:03}"),"ownerId":1,"created":now}
            }))
            .await
            .unwrap();
        queue
            .insert_many([
                doc! {"_id":"valid-delete","ownerId":"owner","created":now},
                doc! {"_id":"valid-creation","ownerId":"owner","created":now,"creating":true},
                doc! {"_id":"wrong-creation","ownerId":"owner","created":now,"creating":[true]},
                doc! {"_id":"wrong-delete","ownerId":"owner","created":now,"creating":[false]},
            ])
            .await
            .unwrap();
        let first = repo.grain_deletion_page(None).await.unwrap();
        assert!(first.jobs.is_empty());
        let last = repo
            .grain_deletion_page(Some(&first.next.unwrap()))
            .await
            .unwrap();
        assert!(last.next.is_none());
        assert_eq!(last.jobs.len(), 1);
        assert_eq!(last.jobs[0].grain_id, "valid-delete");
        let creation = repo.grain_creation_page(None).await.unwrap();
        assert_eq!(creation.jobs.len(), 1);
        assert_eq!(creation.jobs[0].grain_id, "valid-creation");

        repo.db
            .collection::<Document>("grains")
            .insert_many([
                doc! {"_id":"bad-generation","rustPendingUpgrade":true,"rustUpgradeGeneration":"1"},
                doc! {"_id":"bad-flag","rustPendingUpgrade":[true],"rustUpgradeGeneration":1},
                doc! {"_id":"../bad-target","rustPendingUpgrade":true,"rustUpgradeGeneration":1},
                doc! {"_id":"valid-generation","rustPendingUpgrade":true,"rustUpgradeGeneration":5},
            ])
            .await
            .unwrap();
        let pending = repo.upgrade_shutdown_page(None).await.unwrap();
        assert_eq!(pending.jobs.len(), 1);
        assert_eq!(pending.jobs[0].generation, 5);

        let maintenance = repo.db.collection::<Document>("rustShellMaintenance");
        maintenance
            .insert_many([
                doc! {"_id":"storage:valid-owner","storageOwner":"valid-owner"},
                doc! {"_id":"storage:incorrect","storageOwner":"other"},
                doc! {"_id":"wrong","storageOwner":"valid-owner"},
            ])
            .await
            .unwrap();
        assert_eq!(
            repo.storage_recount_page(None, true).await.unwrap().jobs,
            ["valid-owner"]
        );
        let packages = repo.db.collection::<Document>("packages");
        packages
            .insert_many((0..500).map(|i| doc! {"_id":format!("dormant-{i:03}"),"status":"ready"}))
            .await
            .unwrap();
        packages
            .insert_many([
                doc! {"_id":"package-collect","status":"ready","shouldCleanup":true},
                doc! {"_id":"package-recover","status":"delete"},
                doc! {"_id":"package-upload","status":"failed","rustShellUploadCleanup":true},
                doc! {"_id":"package-malformed","status":["delete"]},
            ])
            .await
            .unwrap();
        assert_eq!(
            repo.package_cleanup_page(None).await.unwrap().jobs,
            ["package-collect", "package-recover", "package-upload"]
        );
        let plan = repo
            .db
            .run_command(doc! {"explain":{"find":"packages",
            "filter":{"$and":[deletion_candidates(), {"_id":{"$type":"string"}}]},
            "sort":{"_id":1}, "projection":{"_id":1,"status":1,"shouldCleanup":1,"rustShellUploadCleanup":1},
            "limit":CLEANUP_PAGE_SIZE as i64, "hint":PACKAGE_INDEX},"verbosity":"executionStats"})
            .await
            .unwrap();
        let stats = plan.get_document("executionStats").unwrap();
        assert!(stats.get_i32("totalKeysExamined").unwrap() <= 6, "{stats}");
    }
}
