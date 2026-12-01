//! Resolve clone identity and hold the correct lock through blocking reads and commits.

use super::{m2_content::m2_blocking, AppCore};
use crate::{mc::clones, DmcError, DmcResult, InstanceConfig};
use std::{path::Path, sync::Arc};

impl AppCore {
    pub(super) async fn with_clone_locked<T: Send + 'static>(
        &self,
        instance: &str,
        clone: &str,
        write: bool,
        run: impl FnOnce(&Path, InstanceConfig) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        clones::validate_clone_id(clone)?;
        let locks = &self.instance_locks;
        let guard = if write {
            locks.acquire_for_clone(clone, self.db()?).await?
        } else {
            locks.acquire_clone_mutex(clone).await?
        };
        let p = Arc::clone(self.persistent()?);
        let (inst, cid) = (instance.to_owned(), clone.to_owned());
        m2_blocking(move || {
            let _guard = guard;
            let root = clones::clone_root_for_instance(&p.paths.data_root, &inst, &cid)?;
            if write {
                clones::bisect::require_inactive(&root)?;
            }
            let (config, _) = p.instance_store.load_clone_with_fingerprint(&cid)?;
            if config.id != inst {
                return Err(DmcError::sandbox_violation("副本配置与指定版本不匹配。"));
            }
            run(&root, config)
        })
        .await
    }
}
