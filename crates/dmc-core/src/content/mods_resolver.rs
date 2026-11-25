//! 确定性前置解析和按 Modrinth 文件指纹规划、校验和应用批量更新。

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::LoaderKind;

use super::inspector::{
    inspect_instance, InspectInstanceRequest, InspectedJar, InspectionAnomaly, InspectionReport,
    JarClassification, VersionRange,
};
use super::mods::{
    apply_staged, list_installed_mods, mod_rel, BatchUpdatePlan, InstalledModEntry, ModApplyTarget,
    ModMutationResult, ModUpdateItem,
};
use super::search::{
    check_cancel,
    modrinth::{current_file, matches_hash, primary_file},
    old_remote, published, ModrinthClient, ModrinthFile, ModrinthVersion,
};
use super::{Change, Replacement};

/// 一个远端候选发布及其身份佐证。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CandidateVersionMatch {
    /// Modrinth 项目 slug。
    pub slug: String,
    /// 来源明确声明的模组 ID 或别名。
    pub mod_ids: Vec<String>,
    /// 远端版本和文件元数据。
    pub version: ModrinthVersion,
}

/// 用于向玩家解释自动补前置门禁的候选证据。
pub type MissingDepCandidate = CandidateVersionMatch;

/// 一个唯一核实的前置及待安装文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedMissingDep {
    /// 缺失的模组 ID。
    pub mod_id: String,
    /// 所有声明方的有效交集。
    pub required_range: VersionRange,
    /// 唯一项目的兼容候选。
    pub candidate: MissingDepCandidate,
    /// 所选远端文件。
    pub file: ModrinthFile,
}

/// 证据有歧义或无法核实时的人工候选。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AmbiguousMissingDep {
    /// 缺失的模组 ID。
    pub mod_id: String,
    /// 未进入自动安装的原因。
    pub reason: String,
    /// 可供玩家核对的全部候选证据。
    pub candidates: Vec<MissingDepCandidate>,
}

/// 纯规则对一个缺失能力的判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissingDepDecision {
    /// 虚拟环境能力由实例设置提供。
    SkippedVirtual,
    /// 唯一确定的待安装项。
    Ready(Box<ResolvedMissingDep>),
    /// 需要人工处理。
    Ambiguous(AmbiguousMissingDep),
}

/// 体检报告对应的无 AI 补前置计划。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MissingDepResolutionPlan {
    /// 可以自动安装的唯一匹配。
    pub ready_to_install: Vec<ResolvedMissingDep>,
    /// 留给玩家核对的歧义项和未核实项。
    pub ambiguous_or_unverified: Vec<AmbiguousMissingDep>,
    /// 不参与市场查询的虚拟能力 ID。
    pub skipped_virtual: Vec<String>,
}

fn virtual_id(id: &str) -> bool {
    matches!(
        id,
        "minecraft"
            | "java"
            | "fabricloader"
            | "fabric-loader"
            | "neoforge"
            | "forge"
            | "quilt_loader"
            | "quilt-loader"
    )
}

fn identifying_slug(id: &str, slug: &str) -> bool {
    slug == id || slug == id.replace('_', "-")
}

/// 按可验证的身份、兼容性和非空区间过滤候选，仅允许唯一项目自动安装。
pub fn evaluate_missing_dep_candidates(
    missing_mod_id: &str,
    is_virtual_env: bool,
    required_range: Option<&VersionRange>,
    loader: LoaderKind,
    mc_version: &str,
    candidates: &[CandidateVersionMatch],
) -> MissingDepDecision {
    if is_virtual_env || virtual_id(missing_mod_id) {
        return MissingDepDecision::SkippedVirtual;
    }
    let unverified = |reason: &str| {
        MissingDepDecision::Ambiguous(AmbiguousMissingDep {
            mod_id: missing_mod_id.into(),
            reason: reason.into(),
            candidates: candidates.to_vec(),
        })
    };
    let Some(range) = required_range else {
        return unverified("依赖方版本区间无可验证的交集");
    };
    let mut matches: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for candidate in candidates {
        let version = &candidate.version;
        if !version.project_id.is_empty()
            && version.supports(loader, mc_version)
            && range.matches(&version.version_number)
            && (identifying_slug(missing_mod_id, &candidate.slug)
                || candidate.mod_ids.iter().any(|id| id == missing_mod_id))
        {
            if let Some(file) = primary_file(version) {
                matches
                    .entry(&version.project_id)
                    .or_default()
                    .push((candidate, file));
            }
        }
    }
    if matches.len() != 1 {
        return unverified(if matches.is_empty() {
            "没有核实到兼容文件"
        } else {
            "多个项目同时匹配模组标识"
        });
    }
    let Some((candidate, file)) = matches
        .into_values()
        .flatten()
        .max_by_key(|(candidate, _)| (published(&candidate.version), &candidate.version.id))
    else {
        return unverified("没有核实到兼容文件");
    };
    MissingDepDecision::Ready(Box::new(ResolvedMissingDep {
        mod_id: missing_mod_id.into(),
        required_range: range.clone(),
        candidate: candidate.clone(),
        file: file.clone(),
    }))
}

/// 从 Wave 1 的缺失依赖证据构建计划，只查询能够明确核实的项目标识。
pub async fn plan_missing_deps_zero_ai(
    report: &InspectionReport,
    loader: LoaderKind,
    mc_version: &str,
    client: &ModrinthClient,
    cancel: CancellationToken,
) -> DmcResult<MissingDepResolutionPlan> {
    check_cancel(&cancel)?;
    let mut plan = MissingDepResolutionPlan::default();
    for anomaly in &report.anomalies {
        let InspectionAnomaly::MissingDependency {
            target_mod_id: id,
            is_virtual_env,
            intersected_range,
            ..
        } = anomaly
        else {
            continue;
        };
        let mut candidates = Vec::new();
        if !is_virtual_env && !virtual_id(id) && intersected_range.is_some() {
            let slugs = BTreeSet::from([id.clone(), id.replace('_', "-")]);
            let mut seen = BTreeSet::new();
            for slug in slugs {
                let project = match client.get_project(&slug, cancel.clone()).await {
                    Ok(project) => project,
                    Err(err) if err.code == ErrorCode::NotFound => continue,
                    Err(err) => return Err(err),
                };
                if project.project_type != "mod"
                    || !identifying_slug(id, &project.slug)
                    || !seen.insert(project.id.clone())
                {
                    continue;
                }
                let versions = client
                    .list_project_versions(
                        &project.id,
                        &[loader],
                        &[mc_version.into()],
                        cancel.clone(),
                    )
                    .await?;
                candidates.extend(
                    versions
                        .into_iter()
                        .filter(|v| v.project_id == project.id)
                        .map(|version| CandidateVersionMatch {
                            slug: project.slug.clone(),
                            mod_ids: Vec::new(),
                            version,
                        }),
                );
            }
        }
        match evaluate_missing_dep_candidates(
            id,
            *is_virtual_env,
            intersected_range.as_ref(),
            loader,
            mc_version,
            &candidates,
        ) {
            MissingDepDecision::SkippedVirtual => plan.skipped_virtual.push(id.clone()),
            MissingDepDecision::Ready(item) => plan.ready_to_install.push(*item),
            MissingDepDecision::Ambiguous(item) => plan.ambiguous_or_unverified.push(item),
        }
    }
    Ok(plan)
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
        let update = latest_by_hash.get(&entry.sha512).and_then(|latest| {
            newer_file(current, latest, &entry.sha512).map(|file| (latest, file))
        });
        if let Some((latest, file)) = update {
            plan.updatable.push(ModUpdateItem {
                installed: entry.clone(),
                current: current.clone(),
                latest: latest.clone(),
                file: file.clone(),
            });
        } else {
            plan.up_to_date.push(entry.file_name.clone());
        }
    }
    plan
}

/// 只安装已核实的前置，在提交前复核原体检约束与下载文件的实际模组身份。
pub async fn apply_missing_deps_zero_ai(
    target: ModApplyTarget,
    plan: MissingDepResolutionPlan,
    cancel: CancellationToken,
) -> DmcResult<ModMutationResult> {
    let files = plan
        .ready_to_install
        .iter()
        .map(|item| item.file.clone())
        .collect();
    apply_staged(target, files, "install_missing_deps", BTreeMap::new(), cancel, move |target, files| {
        let report = inspect_instance(&target.inspection)?;
        for (item, (path, _)) in plan.ready_to_install.iter().zip(files) {
            let valid = report.anomalies.iter().any(|a| matches!(a,
                InspectionAnomaly::MissingDependency { target_mod_id, is_virtual_env: false, intersected_range: Some(range), .. }
                if target_mod_id == &item.mod_id && range == &item.required_range));
            let verified = inspect_instance(&InspectInstanceRequest { mods_dir: path.parent().unwrap().into(), ..target.inspection.clone() })?;
            if !valid || virtual_id(&item.mod_id) || !verified.outer_jars.iter().any(|jar| provides(jar, item)) {
                return Err(DmcError::invalid_params("Missing dependency identity or version could not be verified"));
            }
        }
        let mut unique = BTreeMap::new();
        for (path, sha) in files {
            let rel = mod_rel(path.file_name().and_then(|n| n.to_str()).unwrap_or_default())?;
            if unique.insert(rel, (path, sha)).is_some_and(|(_, prev)| prev != sha) {
                return Err(DmcError::invalid_params("Dependency files have colliding names"));
            }
        }
        Ok(unique.into_iter().map(|(rel, (path, sha))| Change {
            rel, old: None, new: Some(Replacement::File(path.clone(), sha.clone())), remote: None
        }).collect())
    }).await
}

fn provides(jar: &InspectedJar, item: &ResolvedMissingDep) -> bool {
    jar.classification == JarClassification::Parsed
        && (jar
            .provided_versions
            .get(&item.mod_id)
            .is_some_and(|v| item.required_range.matches(v))
            || jar.mods.iter().any(|m| {
                (m.mod_id == item.mod_id || m.provides.contains(&item.mod_id))
                    && item.required_range.matches(&m.version)
            })
            || jar.nested_mods.iter().any(|nested| provides(nested, item)))
}

/// 下载并校验计划中的更新，保留启停状态并在单次快照事务内提交。
pub async fn apply_batch_mod_updates_zero_ai(
    target: ModApplyTarget,
    plan: BatchUpdatePlan,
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
        plan.updatable
            .iter()
            .map(|item| (item.installed.rel_path.clone(), old_remote(item)))
            .collect(),
        cancel,
        move |target, files| {
            let installed = list_installed_mods(&target.root)?;
            let mut changes = Vec::new();
            for (item, (path, sha)) in plan.updatable.iter().zip(files) {
                let old_rel = mod_rel(&item.installed.file_name)?;
                let name = if item.installed.enabled {
                    item.file.filename.clone()
                } else {
                    format!("{}.disabled", item.file.filename)
                };
                let rel = mod_rel(&name)?;
                if !installed.contains(&item.installed)
                    || !item
                        .latest
                        .supports(target.inspection.loader, &target.inspection.mc_version)
                    || current_file(&item.current, &item.installed.sha512).is_none()
                    || newer_file(&item.current, &item.latest, &item.installed.sha512)
                        != Some(&item.file)
                {
                    return Err(DmcError::invalid_params(
                        "Update provenance could not be verified",
                    ));
                }
                let remote = Some(old_remote(item));
                let mut old = Some(item.installed.sha256.clone());
                if old_rel != rel {
                    changes.push(Change {
                        rel: old_rel,
                        old: old.take(),
                        new: None,
                        remote: remote.clone(),
                    });
                }
                changes.push(Change {
                    rel,
                    remote: old.is_some().then_some(remote).flatten(),
                    old,
                    new: Some(Replacement::File(path.clone(), sha.clone())),
                });
            }
            Ok(changes)
        },
    )
    .await
}

fn newer_file<'a>(
    current: &ModrinthVersion,
    latest: &'a ModrinthVersion,
    sha512: &str,
) -> Option<&'a ModrinthFile> {
    (latest.project_id == current.project_id
        && latest.id != current.id
        && published(latest)
            .zip(published(current))
            .is_some_and(|(new, old)| new > old))
    .then(|| primary_file(latest))
    .flatten()
    .filter(|file| !matches_hash(file, sha512))
}
