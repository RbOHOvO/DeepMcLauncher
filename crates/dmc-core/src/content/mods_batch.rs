//! 按 Modrinth 版本与文件指纹规划、校验和应用批量更新。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::super::search::{
    modrinth::{current_file, primary_file},
    old_remote, published, ModrinthFile, ModrinthVersion,
};
use super::{apply_staged, mod_rel, read_installed_mods, Change, Replacement};
use super::{InstalledModEntry, ModApplyTarget, ModMutationResult};
use crate::content::inspector::InspectInstanceRequest;
use crate::error::{DmcError, DmcResult};

/// 一个已按远端指纹识别的模组更新。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModUpdateItem {
    /// 当前安装的本地文件和指纹。
    pub installed: InstalledModEntry,
    /// 当前文件对应的发布。
    pub current: ModrinthVersion,
    /// 目标发布及其兼容性证据。
    pub latest: ModrinthVersion,
    /// 新版本主文件。
    pub file: ModrinthFile,
}

/// 自动更新、人工选择、已是最新及未识别文件的计划。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchUpdatePlan {
    /// 可以安全更新的文件。
    pub updatable: Vec<ModUpdateItem>,
    /// 没有更新的兼容版本的文件名。
    pub up_to_date: Vec<String>,
    /// 有更新版本，但无法从发行文件中唯一选出安全目标的文件名。
    #[serde(default)]
    pub needs_manual_selection: Vec<String>,
    /// 当前文件指纹未获远端匹配的文件名。
    pub unmatched_local: Vec<String>,
}

/// 只为由 SHA-512 核实来源且确认有更新的文件生成计划。
pub fn compute_batch_update_plan(
    installed: &[InstalledModEntry],
    current_by_hash: &BTreeMap<String, ModrinthVersion>,
    latest_by_hash: &BTreeMap<String, ModrinthVersion>,
) -> BatchUpdatePlan {
    let mut plan = BatchUpdatePlan::default();
    for entry in installed {
        let Some(current) = current_by_hash
            .get(&entry.sha512)
            .filter(|v| current_file(v, &entry.sha512).is_some())
        else {
            plan.unmatched_local.push(entry.file_name.clone());
            continue;
        };
        let Some(latest) = latest_by_hash
            .get(&entry.sha512)
            .filter(|latest| is_uninstalled_update(current, latest, &entry.sha512))
        else {
            plan.up_to_date.push(entry.file_name.clone());
            continue;
        };
        if let Some(file) = primary_file(latest) {
            plan.updatable.push(ModUpdateItem {
                installed: entry.clone(),
                current: current.clone(),
                latest: latest.clone(),
                file: file.clone(),
            });
        } else {
            plan.needs_manual_selection.push(entry.file_name.clone());
        }
    }
    plan
}

/// 下载并校验计划中的更新，保留启停状态并在单次快照事务内提交。
pub async fn apply_batch_mod_updates_zero_ai(
    target: ModApplyTarget,
    plan: BatchUpdatePlan,
    cancel: CancellationToken,
) -> DmcResult<ModMutationResult> {
    apply_batch_mod_updates_zero_ai_with_call_id(target, plan, None, cancel).await
}

/// 下载并校验计划中的更新，同时向任务中心进度帧透传可选命令 `call_id`。
pub async fn apply_batch_mod_updates_zero_ai_with_call_id(
    target: ModApplyTarget,
    plan: BatchUpdatePlan,
    call_id: Option<String>,
    cancel: CancellationToken,
) -> DmcResult<ModMutationResult> {
    let files = plan
        .updatable
        .iter()
        .map(|item| item.file.clone())
        .collect();
    apply_staged(
        target,
        files,
        "batch_mod_update",
        "mod.batch_update",
        call_id,
        plan.updatable
            .iter()
            .map(|item| (item.installed.rel_path.clone(), old_remote(item)))
            .collect(),
        cancel,
        move |target, files| {
            selected_changes(&target.root, &target.inspection, &plan.updatable, files)
        },
    )
    .await
}

/// 在实例写锁内仅复核选中的原文件，并生成待提交的变更。
pub(super) fn selected_changes(
    root: &Path,
    inspection: &InspectInstanceRequest,
    items: &[ModUpdateItem],
    files: &[(PathBuf, String)],
) -> DmcResult<Vec<Change>> {
    let selected = items
        .iter()
        .map(|item| item.installed.file_name.as_str())
        .collect();
    let entries = read_installed_mods(root, Some(&selected))?;
    let installed: BTreeMap<_, _> = entries
        .iter()
        .map(|entry| (entry.file_name.as_str(), entry))
        .collect();
    let mut changes = Vec::new();
    for (item, (path, sha)) in items.iter().zip(files) {
        let old_rel = mod_rel(&item.installed.file_name)?;
        let name = if item.installed.enabled {
            item.file.filename.clone()
        } else {
            format!("{}.disabled", item.file.filename)
        };
        let rel = mod_rel(&name)?;
        if installed
            .get(item.installed.file_name.as_str())
            .is_none_or(|actual| !matches_installed_file(actual, &item.installed))
            || !item
                .latest
                .supports(inspection.loader, &inspection.mc_version)
            || current_file(&item.current, &item.installed.sha512).is_none()
            || !is_uninstalled_update(&item.current, &item.latest, &item.installed.sha512)
            || primary_file(&item.latest) != Some(&item.file)
        {
            return Err(DmcError::invalid_params(
                "Update provenance could not be verified",
            ));
        }
        let mut remote = Some(old_remote(item));
        let mut old = Some(item.installed.sha256.clone());
        if old_rel != rel {
            changes.push(Change {
                rel: old_rel,
                old: old.take(),
                new: None,
                remote: remote.take(),
            });
        }
        changes.push(Change {
            rel,
            remote,
            old,
            new: Some(Replacement::File(path.clone(), sha.clone())),
        });
    }
    Ok(changes)
}

fn matches_installed_file(actual: &InstalledModEntry, expected: &InstalledModEntry) -> bool {
    actual.file_name == expected.file_name
        && actual.rel_path == expected.rel_path
        && actual.enabled == expected.enabled
        && actual.size_bytes == expected.size_bytes
        && actual.sha256 == expected.sha256
        && actual.sha1 == expected.sha1
        && actual.sha512 == expected.sha512
}

fn is_uninstalled_update(
    current: &ModrinthVersion,
    latest: &ModrinthVersion,
    sha512: &str,
) -> bool {
    latest.project_id == current.project_id
        && latest.id != current.id
        && published(latest)
            .zip(published(current))
            .is_some_and(|(new, old)| new > old)
        && current_file(latest, sha512).is_none()
}
