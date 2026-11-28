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
                    if let Err(error) = service.repository.record_storage_usage(&owner, bytes).await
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
