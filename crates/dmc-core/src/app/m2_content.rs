//! 应用层模组市场、文件维护、体检与脱敏崩报入口。

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

#[path = "m2_crash.rs"]
mod crash_ops;

use super::m2_cached::{compute_mods_fingerprint, enrich_installed_mods_zh};
use super::AppCore;
use crate::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use crate::content::mods::{
    apply_batch_mod_updates_zero_ai, apply_missing_deps_zero_ai, list_installed_mods,
    plan_batch_mod_updates_zero_ai, plan_missing_deps_zero_ai, remove_mod_to_trash,
    toggle_mod_file, BatchUpdatePlan, InstalledModEntry, MissingDepResolutionPlan, ModApplyTarget,
    ModMutationResult,
};
use crate::content::search::{
    search_zh_local, seed_builtin_zh_index, ContentSearchOutcome, ContentSearchRequest,
    ModrinthClient,
};
use crate::content::{checked_path, is_link};
use crate::error::{DmcError, DmcResult};
use crate::mc::{SharedPool, VersionJson};
use crate::security::{resolve_in_sandbox, RedactionExit, Redactor};
use crate::storage::{validate_id, ZhModSearchHit};
use crate::types::SandboxAccessMode;

impl AppCore {
    /// 若词典为空则导入内置译名，返回本次导入条数。
    pub fn ensure_zh_mod_index_seeded(&self) -> DmcResult<usize> {
        if self.meta_cache().is_zh_seeded() {
            return Ok(0);
        }
        let inserted = seed_builtin_zh_index(self.db()?)?;
        self.meta_cache().mark_zh_seeded();
        Ok(inserted)
    }

    /// 查找本地中文与别名词条。
    pub fn search_zh_mods_local(
        &self,
        query: &str,
        limit: usize,
    ) -> DmcResult<Vec<ZhModSearchHit>> {
        self.ensure_zh_mod_index_seeded()?;
        search_zh_local(self.db()?, query, limit)
    }

    /// 用当前全局网络配置构造市场客户端，支持代理热更新。
    pub fn modrinth_client(&self) -> ModrinthClient {
        ModrinthClient::new(self.net_client.current_http())
    }

    /// 查询 Modrinth 市场，以本地词典提供中文反查、二级缓存复用和断网结果。
    pub async fn search_content(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ContentSearchOutcome> {
        self.search_content_cached(req, cancel).await
    }

    /// 读取正式实例配置，先比对 `instance.toml` + `mods/` 磁盘指纹命中热缓存，未变动时 0ms 返回；有改动时在阻塞池执行三层套娃体检。
    pub async fn inspect_instance_mods(&self, instance_id: &str) -> DmcResult<InspectionReport> {
        let id_owned = instance_id.to_owned();
        self.with_inspection(instance_id, move |core, request, toml_fp| {
            let fp = compute_mods_fingerprint(&toml_fp, &request.mods_dir);
            if let Some(hit) = core.meta_cache().get_inspection(&id_owned, &fp) {
                return Ok(hit);
            }
            let report = inspect_instance(&request)?;
            core.meta_cache()
                .put_inspection(&id_owned, fp, report.clone());
            Ok(report)
        })
        .await
    }

    /// 安全读取指定运行的日志尾段，按行再次脱敏后返回。
    pub async fn read_run_log(
        &self,
        instance_id: &str,
        run_id: &str,
        tail_lines: usize,
    ) -> DmcResult<Vec<String>> {
        validate_id(run_id)?;
        let root = self.m2_root(instance_id)?;
        let relative = format!(".dmc/game_logs/{run_id}.log");
        let redactor = Arc::clone(&self.redactor);
        m2_blocking(move || {
            let path = checked_path(&root, &relative)?;
            let (file, _) = crate::storage::metadata_dir::open_regular_nofollow(&path)?;
            read_redacted_tail(file, tail_lines, &redactor)
        })
        .await
    }

    /// 列出实例的已启用和已禁用模组、文件指纹、展示名与内嵌图标（自动关联中文词典）。
    pub async fn list_instance_mods(&self, instance_id: &str) -> DmcResult<Vec<InstalledModEntry>> {
        let root = self.m2_root(instance_id)?;
        let _ = self.ensure_zh_seeded_fast().await;
        let db = self.db_opt().cloned();
        m2_blocking(move || {
            let mut list = list_installed_mods(&root)?;
            enrich_installed_mods_zh(db.as_deref(), &mut list);
            Ok(list)
        })
        .await
    }

    /// 在实例写锁内切换一个模组的启用状态。
    pub async fn toggle_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        enable: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        let res = self
            .with_m2_write(instance_id, move |c| {
                toggle_mod_file(c.root, c.id, &name, enable, c.snapshots, c.trash, c.db)
            })
            .await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 在实例写锁内移除模组并把旧包保留在回收区。
    pub async fn remove_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        has_remote_source: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        let res = self
            .with_m2_write(instance_id, move |c| {
                let s = has_remote_source;
                remove_mod_to_trash(c.root, c.id, &name, s, c.snapshots, c.trash, c.db)
            })
            .await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 体检实例，规划有唯一远端匹配的缺失前置。
    pub async fn plan_instance_missing_deps(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        let (request, report) = self
            .with_inspection(instance_id, |_, request, _| {
                let report = inspect_instance(&request)?;
                Ok((request, report))
            })
            .await?;
        self.plan_missing(&request, &report, cancel).await
    }

    /// 重新核实远端唯一性，并原子安装玩家选中的前置。
    pub async fn apply_instance_missing_deps(
        &self,
        instance_id: &str,
        plan: MissingDepResolutionPlan,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        let target = self.mod_apply_target(instance_id).await?;
        if !plan.ready_to_install.is_empty() {
            let request = target.inspection.clone();
            let report = m2_blocking(move || inspect_instance(&request)).await?;
            let fresh = self
                .plan_missing(&target.inspection, &report, cancel.clone())
                .await?;
            if !plan
                .ready_to_install
                .iter()
                .all(|item| fresh.ready_to_install.contains(item))
            {
                return Err(DmcError::instance_busy("Missing dependency plan changed"));
            }
        }
        let res = apply_missing_deps_zero_ai(target, plan, cancel).await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 按实例环境及已安装模组指纹规划批量更新。
    pub async fn plan_instance_mod_updates(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<BatchUpdatePlan> {
        let config = self.load_instance(instance_id)?;
        let installed = self.list_instance_mods(instance_id).await?;
        plan_batch_mod_updates_zero_ai(
            &installed,
            config.game.loader,
            &config.game.mc_version,
            &self.modrinth_client(),
            cancel,
        )
        .await
    }

    /// 重新核实远端来源与兼容性，在单次事务中应用所选更新。
    pub async fn apply_instance_mod_updates(
        &self,
        instance_id: &str,
        plan: BatchUpdatePlan,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        let target = self.mod_apply_target(instance_id).await?;
        if !plan.updatable.is_empty() {
            let selected = plan
                .updatable
                .iter()
                .map(|item| item.installed.clone())
                .collect::<Vec<_>>();
            let fresh = plan_batch_mod_updates_zero_ai(
                &selected,
                target.inspection.loader,
                &target.inspection.mc_version,
                &self.modrinth_client(),
                cancel.clone(),
            )
            .await?;
            if !plan
                .updatable
                .iter()
                .all(|item| fresh.updatable.contains(item))
            {
                return Err(DmcError::instance_busy("Mod update plan changed"));
            }
        }
        let res = apply_batch_mod_updates_zero_ai(target, plan, cancel).await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 校验正式实例的规范路径与目录边界。
    pub(super) fn m2_root(&self, id: &str) -> DmcResult<PathBuf> {
        validate_id(id)?;
        let base = self.paths()?.instances_dir().canonicalize()?;
        let resolved = resolve_in_sandbox(&base, id, SandboxAccessMode::CoreInternal)?;
        let meta = std::fs::symlink_metadata(base.join(id))?;
        if !meta.is_dir() || is_link(&meta) || resolved != base.join(id) {
            return Err(DmcError::sandbox_violation(
                "Expected a real instance directory",
            ));
        }
        Ok(resolved)
    }

    async fn with_inspection<T: Send + 'static>(
        &self,
        id: &str,
        run: impl FnOnce(&AppCore, InspectInstanceRequest, String) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        let core = self.clone();
        let id = id.to_owned();
        m2_blocking(move || {
            let (request, fingerprint) = core.inspection_request(&id)?;
            run(&core, request, fingerprint)
        })
        .await
    }

    fn inspection_request(&self, id: &str) -> DmcResult<(InspectInstanceRequest, String)> {
        let (config, fingerprint) = self.load_instance_with_fingerprint(id)?;
        let root = self.m2_root(id)?;
        let pool = SharedPool::from_data_root(&self.paths()?.data_root);
        validate_id(&config.game.mc_version)?;
        let path = pool.version_json_path(&config.game.mc_version)?;
        let java_major = match File::open(path) {
            Ok(file) => serde_json::from_reader::<_, VersionJson>(io::BufReader::new(file))?
                .required_java_major(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                infer_default_java_major(&config.game.mc_version)
            }
            Err(err) => return Err(err.into()),
        };
        Ok((
            InspectInstanceRequest {
                mods_dir: checked_path(&root, "mods")?,
                mc_version: config.game.mc_version,
                java_major,
                loader: config.game.loader,
                loader_version: config.game.loader_version,
                budget: Default::default(),
            },
            fingerprint,
        ))
    }

    async fn plan_missing(
        &self,
        request: &InspectInstanceRequest,
        report: &InspectionReport,
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        plan_missing_deps_zero_ai(
            report,
            request.loader,
            &request.mc_version,
            &self.modrinth_client(),
            cancel,
        )
        .await
    }

    async fn mod_apply_target(&self, id: &str) -> DmcResult<ModApplyTarget> {
        let instance_id = id.to_owned();
        self.with_inspection(id, move |core, inspection, toml_sha256| {
            Ok(ModApplyTarget {
                root: core.m2_root(&instance_id)?,
                instance_id,
                toml_sha256,
                inspection,
                locks: core.instance_locks,
                db: Arc::clone(core.db()?),
                trash: core.trash_store()?,
                snapshots: core.snapshot_manager(),
                downloader: core.downloader.clone(),
            })
        })
        .await
    }
}

fn read_redacted_tail(file: File, lines: usize, redactor: &Redactor) -> DmcResult<Vec<String>> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let mut text = Vec::new();
    crate::content::crash::log_text::write_redacted_lines(
        file,
        &mut text,
        MAX_BYTES,
        true,
        redactor,
        RedactionExit::GameLog,
    )?;
    let text =
        String::from_utf8(text).map_err(|_| DmcError::internal("Decoded game log is not UTF-8"))?;
    let mut tail = text
        .lines()
        .rev()
        .take(lines.min(5000))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    tail.reverse();
    Ok(tail)
}

fn infer_default_java_major(mc: &str) -> u32 {
    match crate::java::parse_mc_version_tuple(mc) {
        Some((maj, min, _)) if (maj, min) >= (26, 1) => 25,
        Some((1, min, patch)) if (min, patch) >= (20, 5) => 21,
        Some((1, min, _)) if min >= 18 => 17,
        Some((1, 17, _)) => 16,
        _ => 8,
    }
}

/// 在线程池中执行体检与本地文件处理。
pub(super) async fn m2_blocking<T: Send + 'static>(
    run: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|err| DmcError::internal(format!("Content task failed: {err}")))?
}
