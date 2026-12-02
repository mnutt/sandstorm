//! Best-effort quota accounting shared by active guest sessions on the LocalSet.
use crate::{backend::Backend, repository::Repository};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::Arc,
};

pub struct StorageUsage {
    backend: Backend,
    repository: Arc<Repository>,
    unsupported: Cell<bool>,
    pending: RefCell<HashSet<String>>,
}

impl StorageUsage {
    pub fn new(repository: Arc<Repository>, backend: Backend) -> Rc<Self> {
        Rc::new(Self {
            repository,
            backend,
            unsupported: Cell::new(false),
            pending: RefCell::default(),
        })
    }

    pub fn refresh(self: &Rc<Self>, owner: String) {
        if self.unsupported.get() || !self.pending.borrow_mut().insert(owner.clone()) {
            return;
        }
        let service = self.clone();
        tokio::task::spawn_local(async move {
            let refresh = match service.repository.begin_storage_refresh(&owner).await {
                Ok(Some(refresh)) => refresh,
                result => {
                    if let Err(error) = result {
                        eprintln!("Rust shell storage usage snapshot failed: {error}");
                    }
                    service.pending.borrow_mut().remove(&owner);
                    return;
                }
            };
            let usage = async {
                service
                    .backend
                    .connect()
                    .await?
                    .user_storage_usage(&owner)
                    .await
            }
            .await;
            match usage {
                Ok(Some(bytes)) => {
                    if let Err(error) = service
                        .repository
                        .finish_storage_refresh(refresh, Some(bytes))
                        .await
                    {
                        eprintln!("Rust shell storage usage update failed: {error}");
                    }
                }
                Ok(None) => service.unsupported.set(true),
                Err(error) => eprintln!("Rust shell storage usage query failed: {error}"),
            }
            service.pending.borrow_mut().remove(&owner);
        });
    }
}

/// Complete one durable owner recount. Read at most eight historical grain
/// directories per pass, and never hold a database transaction across disk I/O.
pub(crate) async fn recount(
    repo: &Repository,
    backend: &Backend,
    owner: &str,
) -> Result<(), crate::cleanup::Error> {
    use crate::cleanup::Error;
    let refresh = repo
        .begin_storage_refresh(owner)
        .await?
        .ok_or(Error::Busy)?;
    let whole = backend.connect().await?.user_storage_usage(owner).await?;
    if whole.is_none() {
        for grain in repo.unmeasured_grains(owner).await? {
            let bytes = backend
                .connect()
                .await?
                .grain_storage_usage(owner, &grain)
                .await?;
            repo.backfill_grain_size(owner, &grain, bytes).await?;
        }
    }
    if !repo.finish_storage_refresh(refresh, whole).await? {
        return Err(Error::Busy);
    }
    Ok(())
}
