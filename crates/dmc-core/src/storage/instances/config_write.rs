//! 持实例写锁保存 instance.toml，并从中断写入的快照恢复配置。

use std::rc::Rc;
use uuid::Uuid;

use super::journal::{
    decode, fingerprint, optional_read_journal, read_backup, require_idle, snapshot, Journal,
    ARCHIVE, CONFIG, KIND, MAX_INSTANCE_TOML_BYTES, PENDING,
};
use super::InstanceStore;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::launch_trust::{approved_runtime_fields, trust_key};
use crate::storage::InstanceLockManager;
use crate::types::InstanceConfig;

impl InstanceStore {
    /// 校验乐观修订号 `mutation_rev`、拍前快照并原子递增保存 `instance.toml`（成功后才推进调用方的 `mutation_rev`）。
    pub async fn save_instance_atomic(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        self.save_instance_with_fingerprint(config, None)
            .await
            .map(|_| ())
    }

    /// 在单实例写锁内同时核对 `mutation_rev` 与可选的原始 TOML `SHA-256` 指纹，落盘成功后返回新文件指纹。
    pub async fn save_instance_with_fingerprint(
        &self,
        config: &mut InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<String> {
        config.validate()?;
        let guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        let store = self.clone();
        let candidate = config.clone();
        let expected_fp = expected_toml_sha256.map(|s| s.trim().to_owned());

        let (next_rev, new_fp) = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.save_instance_sync(candidate, expected_fp.as_deref())
        })
        .await
        .map_err(|err| DmcError::internal(format!("Save instance task failed: {err}")))??;

        config.mutation_rev = next_rev;
        Ok(new_fp)
    }

    fn save_instance_sync(
        &self,
        mut config: InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<(u64, String)> {
        let instance = self.dir(&config.id)?;
        let meta = instance.ensure_child(".dmc")?;
        require_idle(&meta)?;
        let old = instance.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?;
        let current = decode(&old, &config.id)?;
        if config.mutation_rev != current.mutation_rev {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance revision has changed",
            ));
        }
        if let Some(expected_fp) = expected_toml_sha256 {
            let actual_fp = fingerprint(&old);
            if !actual_fp.eq_ignore_ascii_case(expected_fp) {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "Instance configuration file was modified externally since it was loaded",
                ));
            }
        }
        config.mutation_rev = current
            .mutation_rev
            .checked_add(1)
            .ok_or_else(|| DmcError::internal("Instance revision overflow"))?;
        let new = encode(&config)?;
        if approved_runtime_fields(&current.runtime) != approved_runtime_fields(&config.runtime) {
            self.db.consume_once(&trust_key(&self.paths, &config.id))?;
        }
        let pending = snapshot(&meta, current.mutation_rev, &old, new.as_bytes())?;
        let new_fp = pending.items[0].expected_new_sha256.clone();
        meta.replace(PENDING, &serde_json::to_vec(&pending)?)?;
        instance.replace(CONFIG, new.as_bytes())?;
        meta.unlink(PENDING)?;
        Ok((config.mutation_rev, new_fp))
    }

    /// 在实例写锁下幂等回滚中断的 `save_instance_config` 事务；若属于其他操作日志则继续保持忙碌留交对应恢复器处理。
    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        let guard = InstanceLockManager.acquire_for_write(id, &self.db).await?;
        let store = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.recover_instance_config_sync(&id)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Recover instance task failed: {err}")))?
    }

    pub(super) fn recover_instance_config_sync(&self, id: &str) -> DmcResult<bool> {
        let instance = self.dir(id)?;
        crate::mc::saves::recover_pending_save_restore(&self.paths.instances_dir().join(id))?;
        let meta = instance.ensure_child(".dmc")?;
        let Some(bytes) = optional_read_journal(&meta, PENDING)? else {
            return Ok(false);
        };
        let pending: Journal = serde_json::from_slice(&bytes)
            .map_err(|_| DmcError::instance_busy("Unrecognized operation journal"))?;
        let [item] = pending.items.as_slice() else {
            return Err(DmcError::instance_busy("Unexpected journal items"));
        };
        let snap_id = Uuid::parse_str(&pending.pre_snapshot_id)
            .map_err(|_| DmcError::invalid_params("Invalid snapshot id"))?
            .to_string();
        if pending.op_kind != KIND
            || item.rel_path != CONFIG
            || !item.existed_before
            || item.old_backup_ref != ARCHIVE
        {
            return Err(DmcError::instance_busy(
                "Pending operation requires its own recovery service",
            ));
        }
        let snaps = Rc::new(meta.child("snapshots")?);
        let snap = snaps.child(&snap_id)?;
        let backup = read_backup(&snap)?;
        if fingerprint(&backup) != item.old_sha256 {
            return Err(DmcError::rollback_missing_files(
                "Instance metadata backup fingerprint mismatch",
            ));
        }
        decode(&backup, id)?;
        let current = fingerprint(&instance.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?);
        if current != item.old_sha256 {
            if current != item.expected_new_sha256 {
                return Err(DmcError::instance_busy(
                    "Instance metadata changed since the interrupted save",
                ));
            }
            instance.replace(CONFIG, &backup)?;
        }
        meta.unlink(PENDING)?;
        Ok(true)
    }
}

pub(super) fn encode(config: &InstanceConfig) -> DmcResult<String> {
    let new = toml::to_string_pretty(config)?;
    if new.len() as u64 > MAX_INSTANCE_TOML_BYTES {
        return Err(DmcError::invalid_params(
            "Encoded instance.toml exceeds 4 MiB limit",
        ));
    }
    Ok(new)
}
