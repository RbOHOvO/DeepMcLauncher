//! 容错实例目录枚举与逐项损坏诊断（避免单个损坏整合包拖垮整个实例列表）。

use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use super::journal::{decode, CONFIG, MAX_INSTANCE_TOML_BYTES};
use super::InstanceStore;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::locks::validate_id;
use crate::types::InstanceConfig;

/// 单个无法正常解析或存在安全违规的实例目录诊断项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenInstanceDiagnostic {
    /// `<DataRoot>/instances/` 下的子目录名。
    pub directory_name: String,
    /// 具体解析失败或沙盒校验错误原因。
    pub error: DmcError,
}

/// 容错实例枚举结果：同时返回全部完好实例与逐个损坏目录的诊断列表。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceListOutcome {
    /// 按 `id` 字典序排好序的完好实例配置列表。
    pub instances: Vec<InstanceConfig>,
    /// 按目录名排序的损坏或越界实例诊断项。
    pub broken: Vec<BrokenInstanceDiagnostic>,
}

impl InstanceStore {
    /// Recover saves and ordinary journals on idle instances, retaining ambiguous changes for review.
    pub(crate) fn recover_journals_on_open(&self) -> DmcResult<()> {
        use crate::mc::saves::{recover_pending_save_restore, SAVE_RESTORE_JOURNAL};
        use crate::storage::InstanceLockManager;
        let trash = crate::storage::TrashStore::new(self.paths.clone(), self.db.clone());
        let base = self.base()?;
        for entry in fs::read_dir(self.paths.instances_dir())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| validate_id(id).is_ok()) else {
                continue;
            };
            let Ok(instance) = base.child(id) else {
                continue;
            };
            let Some(_guard) = InstanceLockManager.try_acquire(id, &self.db)? else {
                continue;
            };
            match instance.child(".dmc").and_then(|meta| {
                Ok(meta.has_file(SAVE_RESTORE_JOURNAL)? || meta.has_file("pending_op.json")?)
            }) {
                Ok(false) => continue,
                Err(err) if err.code == ErrorCode::NotFound => continue,
                Err(err) => {
                    tracing::warn!(instance_id = id, code = %err.code, "Instance journal recovery deferred");
                    continue;
                }
                Ok(true) => {}
            }
            if self.db.require_shared_idle(id, false).is_ok()
                && self.db.list_active_for_instance(id)?.is_empty()
            {
                let result = (|| -> DmcResult<()> {
                    recover_pending_save_restore(&entry.path())?;
                    if crate::storage::pending_op::read_pending_op(&entry.path())?
                        .is_some_and(|op| op.op_kind == super::journal::KIND)
                    {
                        self.recover_instance_config_sync(id)?;
                        return Ok(());
                    }
                    let _trash = trash.lock()?;
                    crate::storage::pending_op::recover(&entry.path(), &trash)?;
                    Ok(())
                })();
                if let Err(err) = result {
                    tracing::warn!(instance_id = id, code = %err.code, "Instance journal recovery deferred");
                }
            }
        }
        Ok(())
    }

    /// 严格模式列出全部实例（遇到任一损坏实例即返回其错误，保持旧接口契约兼容）。
    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        let outcome = self.list_instances_with_diagnostics()?;
        if let Some(first_broken) = outcome.broken.into_iter().next() {
            return Err(first_broken.error);
        }
        Ok(outcome.instances)
    }

    /// 容错扫描 `<DataRoot>/instances/`：保留根目录读取错误，跳过未发布的隐藏目录与并发消失条目，
    /// 将单个损坏或软链目录隔离进 `broken` 而不中断正常实例展示。
    pub fn list_instances_with_diagnostics(&self) -> DmcResult<InstanceListOutcome> {
        let base = self.base()?;
        let mut instances = Vec::new();
        let mut broken = Vec::new();

        for entry in fs::read_dir(self.paths.instances_dir())? {
            let entry = entry?;
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            let raw_name = entry.file_name();
            let Some(id) = raw_name.to_str() else {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: raw_name.to_string_lossy().into_owned(),
                    error: DmcError::invalid_params("Non-UTF8 instance directory name"),
                });
                continue;
            };
            if id.starts_with('.') {
                continue;
            }
            if file_type.is_symlink() {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: DmcError::sandbox_violation("Instance directory must not be a symlink"),
                });
                continue;
            }
            if !file_type.is_dir() {
                continue;
            }
            if let Err(err) = validate_id(id) {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: err,
                });
                continue;
            }
            let dir = match base.child(id) {
                Ok(dir) => dir,
                Err(err) if err.code == ErrorCode::NotFound => continue,
                Err(err) => {
                    broken.push(BrokenInstanceDiagnostic {
                        directory_name: id.to_owned(),
                        error: err,
                    });
                    continue;
                }
            };
            match dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES) {
                Ok(bytes) => match decode(&bytes, id) {
                    Ok(cfg) => instances.push(cfg),
                    Err(err) => broken.push(BrokenInstanceDiagnostic {
                        directory_name: id.to_owned(),
                        error: err,
                    }),
                },
                Err(err) if err.code == ErrorCode::NotFound => {}
                Err(err) => broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: err,
                }),
            }
        }

        instances.sort_by(|a, b| a.id.cmp(&b.id));
        broken.sort_by(|a, b| a.directory_name.cmp(&b.directory_name));
        Ok(InstanceListOutcome { instances, broken })
    }
}
