//! 应用层模组市场、文件维护、体检与脱敏崩报入口。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::AppCore;
use crate::content::crash::{
    analyze_crash, export_redacted_crash_bundle, CrashAnalysisReport, CrashAnalyzeInput,
    CrashBundleExportResult, CrashBundleRequest, ModPackageMapping,
};
use crate::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use crate::content::mods::{
    apply_batch_mod_updates_zero_ai, apply_missing_deps_zero_ai, list_installed_mods,
    plan_batch_mod_updates_zero_ai, plan_missing_deps_zero_ai, remove_mod_to_trash,
    toggle_mod_file, BatchUpdatePlan, InstalledModEntry, MissingDepResolutionPlan, ModApplyTarget,
    ModMutationResult,
};
use crate::content::search::{
    search_content_with_zh_index, search_zh_local, seed_builtin_zh_index, ContentSearchOutcome,
    ContentSearchRequest, ModrinthClient,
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
        seed_builtin_zh_index(self.db()?)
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

    /// 查询 Modrinth 市场，以本地词典提供中文反查和断网结果。
    pub async fn search_content(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ContentSearchOutcome> {
        self.ensure_zh_mod_index_seeded()?;
        search_content_with_zh_index(self.db()?, &self.modrinth_client(), req, cancel).await
    }

    /// 读取正式实例配置，在阻塞池中执行三层套娃体检。
    pub async fn inspect_instance_mods(&self, instance_id: &str) -> DmcResult<InspectionReport> {
        let (request, _) = self.inspection_request(instance_id)?;
        m2_blocking(move || inspect_instance(&request)).await
    }

    /// 以离线规则分析崩溃并用体检包名索引关联堆栈。
    pub async fn analyze_instance_crash(
        &self,
        instance_id: &str,
        exit_code: Option<i32>,
        run_id: Option<String>,
        extra_log_tail: Option<String>,
    ) -> DmcResult<CrashAnalysisReport> {
        let (request, _) = self.inspection_request(instance_id)?;
        let redactor = Arc::clone(&self.redactor);
        m2_blocking(move || {
            let report = inspect_instance(&request)?;
            let root = request.mods_dir.with_file_name("");
            analyze_crash(
                &crash_input(root, run_id, exit_code, extra_log_tail, &report),
                &redactor,
            )
        })
        .await
    }

    /// 用同一份体检结果分析崩溃并导出全文件脱敏的黄金四件套 ZIP。
    pub async fn export_instance_crash_bundle(
        &self,
        instance_id: &str,
        run_id: Option<String>,
        exit_code: Option<i32>,
        output_zip_path: &Path,
    ) -> DmcResult<CrashBundleExportResult> {
        let (request, _) = self.inspection_request(instance_id)?;
        let output_zip_path = output_zip_path.to_owned();
        let redactor = Arc::clone(&self.redactor);
        m2_blocking(move || {
            let report = inspect_instance(&request)?;
            let root = request.mods_dir.with_file_name("");
            let input = crash_input(root, run_id.clone(), exit_code, None, &report);
            let analysis = analyze_crash(&input, &redactor)?;
            export_redacted_crash_bundle(
                &CrashBundleRequest {
                    instance_root: input.instance_root,
                    output_zip_path,
                    run_id,
                    exit_code,
                    analysis,
                    mods_report_text: Some(report.to_redacted_ai_compact_view(&redactor)),
                },
                &redactor,
            )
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
            if !path.is_file() {
                return Err(DmcError::not_found("Run log does not exist"));
            }
            read_redacted_tail(File::open(path)?, tail_lines, &redactor)
        })
        .await
    }

    /// 列出实例的已启用和已禁用模组及其文件指纹。
    pub async fn list_instance_mods(&self, instance_id: &str) -> DmcResult<Vec<InstalledModEntry>> {
        let root = self.m2_root(instance_id)?;
        m2_blocking(move || list_installed_mods(&root)).await
    }

    /// 在实例写锁内切换一个模组的启用状态。
    pub async fn toggle_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        enable: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        self.with_m2_write(instance_id, move |c| {
            toggle_mod_file(c.root, c.id, &name, enable, c.snapshots, c.trash, c.db)
        })
        .await
    }

    /// 在实例写锁内移除模组并把旧包保留在回收区。
    pub async fn remove_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        has_remote_source: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        self.with_m2_write(instance_id, move |c| {
            let s = has_remote_source;
            remove_mod_to_trash(c.root, c.id, &name, s, c.snapshots, c.trash, c.db)
        })
        .await
    }

    /// 体检实例，规划有唯一远端匹配的缺失前置。
    pub async fn plan_instance_missing_deps(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        let (request, _) = self.inspection_request(instance_id)?;
        self.plan_missing(&request, cancel).await
    }

    /// 重新核实远端唯一性，并原子安装玩家选中的前置。
    pub async fn apply_instance_missing_deps(
        &self,
        instance_id: &str,
        plan: MissingDepResolutionPlan,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        let target = self.mod_apply_target(instance_id)?;
        if !plan.ready_to_install.is_empty() {
            let fresh = self
                .plan_missing(&target.inspection, cancel.clone())
                .await?;
            if !plan
                .ready_to_install
                .iter()
                .all(|item| fresh.ready_to_install.contains(item))
            {
                return Err(DmcError::instance_busy("Missing dependency plan changed"));
            }
        }
        apply_missing_deps_zero_ai(target, plan, cancel).await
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
        let target = self.mod_apply_target(instance_id)?;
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
        apply_batch_mod_updates_zero_ai(target, plan, cancel).await
    }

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

    fn inspection_request(&self, id: &str) -> DmcResult<(InspectInstanceRequest, String)> {
        let (config, fingerprint) = self.load_instance_with_fingerprint(id)?;
        let root = self.m2_root(id)?;
        let pool = SharedPool::from_data_root(&self.paths()?.data_root);
        validate_id(&config.game.mc_version)?;
        let path = pool.version_json_path(&config.game.mc_version);
        let java_major = match File::open(path) {
            Ok(file) => serde_json::from_reader::<_, VersionJson>(file)?.required_java_major(),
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
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        let owned = request.clone();
        let report = m2_blocking(move || inspect_instance(&owned)).await?;
        plan_missing_deps_zero_ai(
            &report,
            request.loader,
            &request.mc_version,
            &self.modrinth_client(),
            cancel,
        )
        .await
    }

    fn mod_apply_target(&self, id: &str) -> DmcResult<ModApplyTarget> {
        let (inspection, toml_sha256) = self.inspection_request(id)?;
        Ok(ModApplyTarget {
            root: self.m2_root(id)?,
            instance_id: id.into(),
            toml_sha256,
            inspection,
            locks: self.instance_locks,
            db: Arc::clone(self.db()?),
            trash: self.trash_store()?,
            snapshots: self.snapshot_manager(),
            downloader: self.downloader.clone(),
        })
    }
}

fn crash_input(
    root: PathBuf,
    run_id: Option<String>,
    exit_code: Option<i32>,
    extra_log_tail: Option<String>,
    report: &InspectionReport,
) -> CrashAnalyzeInput {
    CrashAnalyzeInput {
        instance_root: root,
        run_id,
        exit_code,
        extra_log_tail,
        package_index: report
            .package_index
            .iter()
            .map(|entry| ModPackageMapping {
                mod_id: entry.mod_id.clone(),
                file_name: entry.file_name.clone(),
                packages: entry.top_level_packages.clone(),
                display_name: None,
            })
            .collect(),
    }
}

fn read_redacted_tail(mut file: File, lines: usize, redactor: &Redactor) -> DmcResult<Vec<String>> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let offset = file.metadata()?.len().saturating_sub(MAX_BYTES);
    file.seek(SeekFrom::Start(offset.saturating_sub(1)))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    let bytes = if offset > 0 {
        bytes.splitn(2, |&b| b == b'\n').nth(1).unwrap_or_default()
    } else {
        &bytes
    };
    let text = String::from_utf8_lossy(bytes);
    let mut tail = text
        .lines()
        .rev()
        .take(lines.min(5000))
        .map(|line| redactor.redact_for_exit(RedactionExit::GameLog, line))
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

pub(super) async fn m2_blocking<T: Send + 'static>(
    run: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|err| DmcError::internal(format!("Content task failed: {err}")))?
}
