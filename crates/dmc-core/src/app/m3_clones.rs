//! 在应用核心中绑定副本生命周期、定向文件操作和会话产物。

use std::path::Path;
use std::sync::Arc;

use super::{m2_content::m2_blocking, AppCore};
use crate::content::crash::{
    analyze_crash_for_run, CrashAnalysisReport, CrashAnalyzeInput, ModPackageMapping,
};
use crate::content::inspector::{inspect_instance, InspectionReport};
use crate::content::mods::{list_installed_mods, mod_rel, InstalledModEntry, ModMutationResult};
use crate::mc::clones::{self, CloneApplyOutcome, CloneApplyRequest, CloneDiffReport, CloneMeta};
use crate::mc::SharedPool;
use crate::security::RedactionExit::ToolResult;
use crate::storage::{
    clone_io, validate_id, ArtifactPage, ArtifactStore, ArtifactSummary, WorkspaceEntry,
    WorkspaceSearchHit, WorkspaceStore, WorkspaceWriteOutcome,
};
use crate::{DmcError, DmcResult, InstanceConfig, SandboxAccessMode};

impl AppCore {
    /// 获取绑定当前数据根的产物存储。
    pub fn artifact_store(&self) -> DmcResult<ArtifactStore> {
        Ok(ArtifactStore::new(&self.paths()?.data_root))
    }

    /// 脱敏并写入可信会话的外置产物。
    pub async fn write_redacted_artifact(
        &self,
        session_id: &str,
        content: &str,
    ) -> DmcResult<ArtifactSummary> {
        let store = self.artifact_store()?;
        let (session, content, redactor) = (
            session_id.to_owned(),
            content.to_owned(),
            Arc::clone(self.redactor()),
        );
        m2_blocking(move || store.write_redacted_artifact(&session, &content, &redactor)).await
    }

    /// 在可信会话范围内获取脱敏产物的一页。
    pub async fn read_artifact_page(
        &self,
        session_id: &str,
        artifact_id: &str,
        offset_line: usize,
        limit_lines: usize,
    ) -> DmcResult<ArtifactPage> {
        let store = self.artifact_store()?;
        let (session, artifact) = (session_id.to_owned(), artifact_id.to_owned());
        m2_blocking(move || store.read_artifact_page(&session, &artifact, offset_line, limit_lines))
            .await
    }

    /// 清理当前数据根中超龄或超容量的产物。
    pub async fn cleanup_artifacts(&self, now_unix: i64) -> DmcResult<usize> {
        let store = self.artifact_store()?;
        m2_blocking(move || store.cleanup_expired_and_oversize(now_unix)).await
    }

    /// 从正式实例创建物理隔离副本。
    pub async fn create_instance_clone(&self, instance_id: &str) -> DmcResult<CloneMeta> {
        clones::create_clone(&self.paths()?.data_root, instance_id).await
    }

    /// 对比副本及正式实例的玩家文件（保留进程内副本互斥锁，但不被运行中的副本试跑进程阻断）。
    pub async fn diff_instance_clone(&self, clone_id: &str) -> DmcResult<CloneDiffReport> {
        clones::validate_clone_id(clone_id)?;
        let guard = self.instance_locks.acquire_clone_mutex(clone_id).await?;
        let data = self.paths()?.data_root.clone();
        let id = clone_id.to_owned();
        m2_blocking(move || {
            let _guard = guard;
            clones::diff_clone(&data, &id)
        })
        .await
    }

    /// 登记一次归属于指定副本的已结束试跑。
    pub async fn mark_clone_trial_verified(
        &self,
        clone_id: &str,
        run_id: &str,
    ) -> DmcResult<CloneMeta> {
        clones::mark_trial_verified(&self.paths()?.data_root, clone_id, run_id, self.db()?).await
    }

    /// 写入正式实例并在成功后销毁副本。
    pub async fn apply_instance_clone(
        &self,
        req: CloneApplyRequest,
    ) -> DmcResult<CloneApplyOutcome> {
        clones::apply_clone(
            &self.paths()?.data_root,
            req,
            self.snapshot_manager(),
            self.trash_store()?,
            Arc::clone(self.db()?),
        )
        .await
    }

    /// 销毁未运行的隔离副本。
    pub async fn discard_instance_clone(&self, clone_id: &str) -> DmcResult<()> {
        clones::discard_clone(&self.paths()?.data_root, clone_id, self.db()?).await
    }

    /// 对正式实例或其隔离副本执行模组体检。
    pub async fn inspect_target_mods(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
    ) -> DmcResult<InspectionReport> {
        let Some(clone_id) = clone_id else {
            return self.inspect_instance_mods(instance_id).await;
        };
        let pool = SharedPool::from_data_root(&self.paths()?.data_root);
        self.with_clone_locked(instance_id, clone_id, false, move |root, config| {
            inspect_instance(&clones::inspect_request(&pool, root, config)?)
        })
        .await
    }

    /// 离线分析副本崩溃。日志运行标识必须归属于同一副本。
    pub async fn analyze_clone_crash(
        &self,
        instance_id: &str,
        clone_id: &str,
        exit_code: Option<i32>,
        run_id: Option<String>,
        extra_log_tail: Option<String>,
    ) -> DmcResult<CrashAnalysisReport> {
        let pool = SharedPool::from_data_root(&self.paths()?.data_root);
        let db = Arc::clone(self.db()?);
        let redactor = Arc::clone(self.redactor());
        let clone_id_owned = clone_id.to_owned();
        self.with_clone_locked(instance_id, clone_id, false, move |root, config| {
            let run = run_id
                .as_deref()
                .map(|id| {
                    validate_id(id)?;
                    db.get_run(id)?
                        .filter(|run| {
                            run.clone_id.as_deref() == Some(&clone_id_owned)
                                && run.is_clone
                                && run.instance_id == config.id
                        })
                        .ok_or_else(|| DmcError::sandbox_violation("运行标识不属于指定副本。"))
                })
                .transpose()?;
            let report = inspect_instance(&clones::inspect_request(&pool, root, config)?)?;
            analyze_crash_for_run(
                &CrashAnalyzeInput {
                    instance_root: root.into(),
                    run_id,
                    exit_code,
                    extra_log_tail,
                    package_index: report
                        .package_index
                        .into_iter()
                        .map(|entry| ModPackageMapping {
                            mod_id: entry.mod_id,
                            file_name: entry.file_name,
                            packages: entry.top_level_packages,
                            display_name: None,
                        })
                        .collect(),
                },
                &redactor,
                run.as_ref(),
            )
        })
        .await
    }

    /// 列出指定副本的已启用和已禁用模组。
    pub async fn list_clone_mods(
        &self,
        instance_id: &str,
        clone_id: &str,
    ) -> DmcResult<Vec<InstalledModEntry>> {
        self.with_clone_locked(instance_id, clone_id, false, |r, _| list_installed_mods(r))
            .await
    }

    /// 原子切换副本内的模组启用状态。
    pub async fn toggle_clone_mod(
        &self,
        instance_id: &str,
        clone_id: &str,
        file_name: &str,
        enable: bool,
    ) -> DmcResult<ModMutationResult> {
        let source = mod_rel(file_name)?;
        self.with_clone_locked(instance_id, clone_id, true, move |root, config| {
            if clone_io::open(root, &source)?.is_none() {
                return Err(DmcError::not_found("副本内没有此模组。"));
            }
            let disabled = source.to_ascii_lowercase().ends_with(".disabled");
            let mut paths = Vec::new();
            if disabled == enable {
                let target = if disabled {
                    source[..source.len() - ".disabled".len()].to_owned()
                } else {
                    format!("{source}.disabled")
                };
                clone_io::rename_mod(root, &source, &target)?;
                paths.extend([source, target]);
            }
            Ok(clone_mod_result(config, paths))
        })
        .await
    }

    /// 删除指定副本内的模组。
    pub async fn remove_clone_mod(
        &self,
        instance_id: &str,
        clone_id: &str,
        file_name: &str,
    ) -> DmcResult<ModMutationResult> {
        let rel = mod_rel(file_name)?;
        self.with_clone_locked(instance_id, clone_id, true, move |root, config| {
            if clone_io::open(root, &rel)?.is_none() {
                return Err(DmcError::not_found("副本内没有此模组。"));
            }
            clone_io::unlink(root, &rel)?;
            Ok(clone_mod_result(config, vec![rel]))
        })
        .await
    }

    /// 列出指定副本工作区的白名单目录项。
    pub async fn workspace_list_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
    ) -> DmcResult<Vec<WorkspaceEntry>> {
        self.with_clone_workspace(instance_id, clone_id, path, false, |store, path| {
            let mut items = store.list_dir(path)?;
            items.retain(|item| clones::is_clone_player_path(&item.rel_path));
            Ok(items)
        })
        .await
    }

    /// 分页读取指定副本工作区的脱敏文本。
    pub async fn workspace_read_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
        offset: usize,
        limit: usize,
        max_bytes: Option<u64>,
    ) -> DmcResult<String> {
        let redactor = Arc::clone(self.redactor());
        self.with_clone_workspace(instance_id, clone_id, path, false, move |store, path| {
            let text = store.read_text(path, offset, limit, max_bytes)?;
            Ok(redactor.redact_for_exit(ToolResult, &text))
        })
        .await
    }

    /// 原子写入指定副本白名单下的文本。
    pub async fn workspace_write_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
        text: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let text = text.to_owned();
        self.with_clone_workspace(instance_id, clone_id, path, true, move |store, path| {
            store.write_text(path, &text)
        })
        .await
    }

    /// 替换指定副本文件内唯一匹配的字面文本。
    pub async fn workspace_edit_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
        old: &str,
        new: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let (old, new) = (old.to_owned(), new.to_owned());
        self.with_clone_workspace(instance_id, clone_id, path, true, move |store, path| {
            store.edit_text(path, &old, &new)
        })
        .await
    }

    /// 删除指定副本的单个白名单文件。
    pub async fn workspace_delete_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
    ) -> DmcResult<()> {
        self.with_clone_workspace(instance_id, clone_id, path, true, |s, p| s.delete_entry(p))
            .await
    }

    /// 在指定副本工作区搜索并返回脱敏命中内容。
    #[allow(clippy::too_many_arguments)]
    pub async fn workspace_search_clone(
        &self,
        instance_id: &str,
        clone_id: &str,
        path: &str,
        query: &str,
        case_insensitive: bool,
        max_files: usize,
        max_hits: usize,
    ) -> DmcResult<Vec<WorkspaceSearchHit>> {
        let (query, redactor) = (query.to_owned(), Arc::clone(self.redactor()));
        self.with_clone_workspace(instance_id, clone_id, path, false, move |store, path| {
            let mut hits =
                store.search_text(path, &query, case_insensitive, max_files, max_hits)?;
            hits.retain(|hit| clones::is_clone_player_path(&hit.rel_path));
            for hit in &mut hits {
                hit.text = redactor.redact_for_exit(ToolResult, &hit.text);
            }
            Ok(hits)
        })
        .await
    }

    async fn with_clone_workspace<T: Send + 'static>(
        &self,
        instance: &str,
        clone: &str,
        path: &str,
        write: bool,
        run: impl FnOnce(&WorkspaceStore, &str) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        let path = path.to_owned();
        self.with_clone_locked(instance, clone, write, move |root, _| {
            let resolved =
                crate::security::resolve_in_sandbox(root, &path, SandboxAccessMode::PlayerContent)?;
            let path = path
                .split(['/', '\\'])
                .filter(|p| !matches!(*p, "" | "."))
                .collect::<Vec<_>>()
                .join("/");
            if !clones::is_clone_player_path(&path) || resolved != root.canonicalize()?.join(&path)
            {
                return Err(DmcError::sandbox_violation("路径不在副本玩家文件范围内。"));
            }
            run(&WorkspaceStore::new(root), &path)
        })
        .await
    }

    async fn with_clone_locked<T: Send + 'static>(
        &self,
        instance: &str,
        clone: &str,
        write: bool,
        run: impl FnOnce(&Path, InstanceConfig) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        clones::validate_clone_id(clone)?;
        let guard = if write {
            self.instance_locks
                .acquire_for_clone(clone, self.db()?)
                .await?
        } else {
            self.instance_locks.acquire_clone_mutex(clone).await?
        };
        let persistence = Arc::clone(self.persistent()?);
        let (instance, clone) = (instance.to_owned(), clone.to_owned());
        m2_blocking(move || {
            let _guard = guard;
            let root =
                clones::clone_root_for_instance(&persistence.paths.data_root, &instance, &clone)?;
            let (config, _) = persistence
                .instance_store
                .load_clone_with_fingerprint(&clone)?;
            if config.id != instance {
                return Err(DmcError::sandbox_violation("副本配置与指定实例不匹配。"));
            }
            run(&root, config)
        })
        .await
    }
}

fn clone_mod_result(config: InstanceConfig, changed_paths: Vec<String>) -> ModMutationResult {
    ModMutationResult {
        mutation_rev: config.mutation_rev,
        pre_snapshot_id: None,
        changed_paths,
        before_fingerprints: Default::default(),
    }
}
