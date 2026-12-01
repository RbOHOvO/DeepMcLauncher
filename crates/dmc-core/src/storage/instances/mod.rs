//! 单源真值实例存储引擎（`InstanceStore`，对应 `<DataRoot>/instances/<id>/instance.toml`）。
//!
//! 每次修改正式实例均持有单实例写锁、同时核验单调递增 `mutation_rev` 与原始 TOML SHA-256 基线指纹（防手改被静默覆盖），
//! 先拍 `configs.tar.zst` 快照并写 `pending_op.json` 日志再原子替换，全程在阻塞池执行不卡 Tokio 线程（INV-06）。

mod config_write;
mod journal;
mod listing;

use std::fs;
use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

/// 实例扫描结果与损坏诊断。
pub use self::listing::{BrokenInstanceDiagnostic, InstanceListOutcome};

use self::journal::{
    cleanup_single_tombstone, decode, fingerprint, require_idle, sweep_pending_deletions,
    tombstone_names, PendingInstanceDeletion, CONFIG, MAX_INSTANCE_TOML_BYTES, PENDING,
};
use super::launch_trust::trust_key;
use super::{locks::validate_id, metadata_dir::MetadataDir, AppDb, FsPaths, InstanceLockManager};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::InstanceConfig;

/// A pinned directory handle prevents file-ID reuse while an approval is outstanding.
#[derive(Debug, Clone)]
pub(crate) struct InstanceIdentity(Arc<fs::File>);

impl InstanceIdentity {
    pub(crate) fn verify_at(&self, dir: &super::dir_handle::BoundDir) -> DmcResult<()> {
        self.verify(dir.metadata_dir())
    }

    fn verify(&self, dir: &MetadataDir) -> DmcResult<()> {
        if dir.identity()? != super::metadata_dir::file_identity(&self.0)? {
            return Err(DmcError::conflict(
                "The approved instance was replaced. Request fresh approval.",
            ));
        }
        Ok(())
    }
}

/// 计算原始 `instance.toml` 字节流的小写十六进制 `SHA-256` 基线指纹。
pub fn compute_toml_fingerprint(bytes: &[u8]) -> String {
    fingerprint(bytes)
}

/// 负责正式实例创建、双重乐观并发保存、中断恢复与可恢复 L3 删除的持久化仓库。
#[derive(Debug, Clone)]
pub struct InstanceStore {
    /// 持久化实例所在的双根目录。
    pub(super) paths: FsPaths,
    /// 用于核实实例运行状态的数据库。
    pub(super) db: Arc<AppDb>,
    events: Option<crate::EventBus>,
}

impl InstanceStore {
    /// 初始化 `<DataRoot>` 标准目录并做同卷校验（调用方在会话期持有应用单写者锁 `AppLock`）。
    pub fn new(paths: FsPaths, db: Arc<AppDb>) -> DmcResult<Self> {
        paths.ensure_data_dirs()?;
        Ok(Self {
            paths,
            db,
            events: None,
        })
    }

    pub(crate) fn with_events(mut self, events: crate::EventBus) -> Self {
        self.events = Some(events);
        self
    }

    fn inventory_changed(&self, id: &str, change: &str) {
        if let Some(events) = &self.events {
            events.publish_typed(
                crate::events::TOPIC_INVENTORY_CHANGED,
                &serde_json::json!({"instance_id": id, "change": change}),
            );
        }
    }

    /// 从绑定的数据根打开正式实例目录。
    pub(super) fn base(&self) -> DmcResult<Rc<MetadataDir>> {
        let data = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        Ok(Rc::new(data.child("instances")?))
    }

    /// 在正式实例目录中打开指定实例。
    pub(super) fn dir(&self, id: &str) -> DmcResult<Rc<MetadataDir>> {
        validate_id(id)?;
        Ok(Rc::new(self.base()?.child(id)?))
    }

    /// 持实例写锁时，从正式目录绑定同一个配置读取与写入目标。
    pub(crate) fn bind_instance(
        &self,
        id: &str,
    ) -> DmcResult<(super::dir_handle::BoundDir, InstanceConfig, String)> {
        let dir = super::dir_handle::BoundDir::from_metadata(
            self.dir(id)?.duplicate()?,
            self.paths.instances_dir().canonicalize()?.join(id),
        )?;
        dir.verify()?;
        let bytes = dir
            .target(std::path::Path::new(CONFIG), false)?
            .read_bounded(MAX_INSTANCE_TOML_BYTES)?;
        Ok((dir, decode(&bytes, id)?, fingerprint(&bytes)))
    }

    /// 检查 `<DataRoot>/instances/<id>/.dmc/pending_op.json` 是否存在未收尾的事务日志。
    /// 启动路径必须在登记 `STARTING` 前调用此检查，防止半残实例带伤启动并反过来锁死恢复流程。
    pub fn has_pending_op(&self, id: &str) -> DmcResult<bool> {
        let instance = self.dir(id)?;
        match instance.child(".dmc") {
            Ok(meta) => meta.has_file(PENDING),
            Err(err) if err.code == ErrorCode::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 若目标实例存在未完成的 `pending_op.json`，直接返回 `INSTANCE_BUSY` 提示先执行恢复。
    pub fn require_no_pending_op(&self, id: &str) -> DmcResult<()> {
        if self.has_pending_op(id)? {
            return Err(DmcError::instance_busy(
                "Instance has an unfinished operation; run recovery first",
            ));
        }
        Ok(())
    }

    /// 加载并校验指定正式实例的 `instance.toml`。
    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        decode(&self.read_config(id)?, id)
    }

    /// 加载 `instance.toml` 并同时返回 `(InstanceConfig, 原始 TOML SHA-256)`，用于拦截不改 `mutation_rev` 的外部手改。
    pub fn load_instance_with_fingerprint(&self, id: &str) -> DmcResult<(InstanceConfig, String)> {
        let bytes = self.read_config(id)?;
        Ok((decode(&bytes, id)?, fingerprint(&bytes)))
    }

    fn read_config(&self, id: &str) -> DmcResult<Vec<u8>> {
        self.dir(id)?.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
    }

    /// 校验 `clone_id` 为安全单段目录后，从隔离副本 `<DataRoot>/clones/<clone_id>/instance.toml` 加载配置与指纹。
    pub fn load_clone_with_fingerprint(
        &self,
        clone_id: &str,
    ) -> DmcResult<(InstanceConfig, String)> {
        let bytes = self.read_clone_config(clone_id)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("Non-UTF8 clone instance.toml"))?;
        let config: InstanceConfig = toml::from_str(text)
            .map_err(|_| DmcError::invalid_params("Invalid clone instance.toml"))?;
        config.validate()?;
        Ok((config, fingerprint(&bytes)))
    }

    fn read_clone_config(&self, clone_id: &str) -> DmcResult<Vec<u8>> {
        validate_id(clone_id)?;
        let data = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        let clones = Rc::new(data.child("clones")?);
        let clone_dir = clones.child(clone_id)?;
        clone_dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)
    }

    /// Recheck the bytes of an already validated preflight target after inspection.
    pub(crate) fn config_fingerprint(&self, id: &str, clone_id: Option<&str>) -> DmcResult<String> {
        let bytes = match clone_id {
            Some(cid) => self.read_clone_config(cid)?,
            None => self.read_config(id)?,
        };
        Ok(fingerprint(&bytes))
    }

    /// 在 `.creating-<uuid>` 临时目录构建完整实例目录树，落盘成功后通过排他重命名原子发布为正式实例。
    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        self.create_instance_with_identity(config).await.map(drop)
    }

    /// Pin the staged directory before publication so a failed import can retire only its own instance.
    pub(crate) async fn create_instance_with_identity(
        &self,
        config: &InstanceConfig,
    ) -> DmcResult<InstanceIdentity> {
        config.validate()?;
        let guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        if config.mutation_rev != 0 {
            return Err(DmcError::invalid_params(
                "A new instance must start at revision zero",
            ));
        }
        let store = self.clone();
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.create_instance_sync(&config)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Create instance task failed: {err}")))?
    }

    fn create_instance_sync(&self, config: &InstanceConfig) -> DmcResult<InstanceIdentity> {
        let base = self.base()?;
        let encoded = config_write::encode(config)?;
        let staging = format!(".creating-{}", Uuid::new_v4());
        base.mkdir(&staging)?;
        let result = (|| {
            let instance = Rc::new(base.child(&staging)?);
            instance.mkdir(".dmc")?;
            let meta = Rc::new(instance.child(".dmc")?);
            for name in ["snapshots", "sessions", "game_logs"] {
                meta.mkdir(name)?;
            }
            for name in [
                "mods",
                "config",
                "defaultconfigs",
                "kubejs",
                "datapacks",
                "resourcepacks",
                "shaderpacks",
                "screenshots",
                "saves",
                "logs",
                "crash-reports",
            ] {
                instance.mkdir(name)?;
            }
            instance.replace(CONFIG, encoded.as_bytes())?;
            Ok(InstanceIdentity(Arc::new(instance.pin_identity()?)))
        })();
        let result = result.and_then(|identity| {
            base.publish(&staging, &config.id)?;
            self.inventory_changed(&config.id, "created");
            Ok(identity)
        });
        if result.is_err() {
            let _ = fs::remove_dir_all(self.paths.instances_dir().join(&staging));
        }
        result
    }

    pub(crate) fn capture_identity(&self, id: &str) -> DmcResult<InstanceIdentity> {
        Ok(InstanceIdentity(Arc::new(self.dir(id)?.pin_identity()?)))
    }

    /// 经桌面端真人类 L3 红框弹窗确认后执行的底层实例删除原语（持 `acquire_for_delete` 拦截任何运行中关联副本）。
    pub async fn delete_instance_dir(&self, id: &str) -> DmcResult<()> {
        let expected = self.capture_identity(id)?;
        self.delete_instance_checked(id, &expected).await
    }

    pub(crate) async fn delete_instance_checked(
        &self,
        id: &str,
        expected: &InstanceIdentity,
    ) -> DmcResult<()> {
        let guard = InstanceLockManager.acquire_for_delete(id, &self.db).await?;
        let expected = expected.clone();
        let store = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.delete_instance_dir_sync(&id, &expected)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Delete instance task failed: {err}")))?
    }

    fn delete_instance_dir_sync(&self, id: &str, expected: &InstanceIdentity) -> DmcResult<()> {
        let base = self.base()?;
        {
            let dir = Rc::new(base.child(id)?);
            expected.verify(&dir)?;
            decode(&dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?, id)?;
            require_idle(dir.ensure_child(".dmc")?.as_ref())?;
        }
        // 先落盘 `.deleting-<uuid>.json` 墓碑记录，再原子下架原目录，确保中途断电重启后仍能定位并继续清理残留。
        let (tomb_dir, marker_name) = tombstone_names(Uuid::new_v4());
        let record = PendingInstanceDeletion {
            identity: Some(super::metadata_dir::file_identity(&expected.0)?),
            tomb_dir: tomb_dir.clone(),
            original_id: id.to_owned(),
            created_at: Utc::now().to_rfc3339(),
        };
        self.db.consume_once(&trust_key(&self.paths, id))?;
        base.replace(&marker_name, &serde_json::to_vec(&record)?)?;
        expected.verify(&base.child(id)?)?;
        if let Err(err) = base.publish(id, &tomb_dir) {
            let _ = base.unlink(&marker_name);
            return Err(err);
        }
        if let Err(err) = expected.verify(&base.child(&tomb_dir)?) {
            // Restore only into an unoccupied name if a non-cooperating writer swapped the source.
            base.unlink(&marker_name)?;
            base.publish(&tomb_dir, id)?;
            return Err(err);
        }
        self.inventory_changed(id, "deleted");
        cleanup_single_tombstone(
            &self.paths.instances_dir(),
            &base,
            id,
            &tomb_dir,
            &marker_name,
        )
    }

    /// 扫描并清理上次删除中断遗留的已验证 `.deleting-<uuid>` 目录与记录（须在持有 `AppLock` 时调用）。
    pub fn recover_pending_deletions(&self) -> DmcResult<usize> {
        let base = self.base()?;
        sweep_pending_deletions(&self.db, &self.paths.instances_dir(), &base)
    }

    /// 在 Tokio 阻塞池中执行 `recover_pending_deletions`。
    pub async fn recover_pending_deletions_async(&self) -> DmcResult<usize> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.recover_pending_deletions())
            .await
            .map_err(|err| {
                DmcError::internal(format!("Recover pending deletions task failed: {err}"))
            })?
    }
}

#[cfg(test)]
#[path = "../tests/instances.rs"]
mod tests;
