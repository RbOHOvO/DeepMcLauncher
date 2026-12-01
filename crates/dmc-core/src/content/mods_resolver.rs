//! 确定性前置解析和按 Modrinth 文件指纹规划、校验和应用批量更新。

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::LoaderKind;

use super::inspector::equivalents::{
    canonical_modrinth_slugs, is_builtin_language_provider, known_equivalents, normalize_mod_id,
};
use super::inspector::{
    inspect_instance, InspectInstanceRequest, InspectedJar, InspectionAnomaly, InspectionReport,
    JarClassification, VersionRange,
};
use super::mods::{apply_staged, mod_rel, ModApplyTarget, ModMutationResult};
use super::search::{
    check_cancel, modrinth::primary_file, published, ModrinthClient, ModrinthFile, ModrinthVersion,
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

/// 证据有歧义、存在多种可选前置或无法核实时的人工候选。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AmbiguousMissingDep {
    /// 缺失的模组 ID。
    pub mod_id: String,
    /// 未进入自动安装的原因。
    pub reason: String,
    /// 可供玩家核对的全部候选证据。
    pub candidates: Vec<MissingDepCandidate>,
    /// 同槽位可任选其一安装的替代模组 ID（非空时提示用户按需挑选）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<String>,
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
    ) || is_builtin_language_provider(id)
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
            alternatives: Vec::new(),
        })
    };
    let Some(range) = required_range else {
        return unverified("依赖方版本区间无可验证的交集");
    };
    let matches = candidates.iter().filter(|candidate| {
        let version = &candidate.version;
        !version.project_id.trim().is_empty()
            && version.supports(loader, mc_version)
            && range.matches(&version.version_number)
            && (identifying_slug(missing_mod_id, &candidate.slug)
                || candidate.mod_ids.iter().any(|id| id == missing_mod_id))
    });
    let projects: BTreeSet<_> = matches.clone().map(|c| &c.version.project_id).collect();
    if projects.len() > 1 {
        return unverified("多个项目同时匹配模组标识");
    }
    let Some((candidate, file)) = matches
        .filter_map(|c| Some((c, primary_file(&c.version)?)))
        .max_by_key(|(c, _)| (published(&c.version), &c.version.id))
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

async fn fetch_slug_candidates(
    target_id: &str,
    loader: LoaderKind,
    mc_version: &str,
    client: &ModrinthClient,
    seen: &mut BTreeSet<String>,
    cancel: &CancellationToken,
) -> DmcResult<Vec<CandidateVersionMatch>> {
    let slugs = canonical_modrinth_slugs(loader, target_id);
    let mut out = Vec::new();
    for slug in &slugs {
        let project = match client.get_project(slug, cancel.clone()).await {
            Ok(project) => project,
            Err(err) if err.code == ErrorCode::NotFound => continue,
            Err(err) => return Err(err),
        };
        let direct_match = identifying_slug(target_id, &project.slug);
        if project.project_type != "mod"
            || (!direct_match && !slugs.contains(&project.slug))
            || !seen.insert(project.id.clone())
        {
            continue;
        }
        let versions = client
            .list_project_versions(&project.id, &[loader], &[mc_version.into()], cancel.clone())
            .await?;
        out.extend(
            versions
                .into_iter()
                .filter(|v| v.project_id == project.id)
                .map(|version| CandidateVersionMatch {
                    slug: project.slug.clone(),
                    mod_ids: if direct_match {
                        Vec::new()
                    } else {
                        vec![target_id.to_owned()]
                    },
                    version,
                }),
        );
    }
    Ok(out)
}

/// 从 Wave 1 的缺失依赖证据构建计划，只查询能够明确核实的项目标识；存在多选替代前置时交由玩家选择。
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
            alternatives,
            ..
        } = anomaly
        else {
            continue;
        };
        if *is_virtual_env || virtual_id(id) {
            plan.skipped_virtual.push(id.clone());
            continue;
        }
        // 存在多种可互换/任选前置时绝不擅自自动选装，收集各候选最新版供玩家挑选。
        if !alternatives.is_empty() {
            let mut seen = BTreeSet::new();
            let mut choices = Vec::new();
            for option_id in std::iter::once(id).chain(alternatives.iter()) {
                let fetched = match fetch_slug_candidates(
                    option_id, loader, mc_version, client, &mut seen, &cancel,
                )
                .await
                {
                    Ok(items) => items,
                    Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
                    Err(_) => continue,
                };
                if let Some(best) = fetched
                    .into_iter()
                    .filter(|c| {
                        c.version.supports(loader, mc_version) && primary_file(&c.version).is_some()
                    })
                    .max_by_key(|c| (published(&c.version), c.version.id.clone()))
                {
                    choices.push(best);
                }
            }
            plan.ambiguous_or_unverified.push(AmbiguousMissingDep {
                mod_id: id.clone(),
                reason: "存在多种可选前置，请按需任选其一安装".into(),
                candidates: choices,
                alternatives: alternatives.clone(),
            });
            continue;
        }
        let mut candidates = Vec::new();
        if intersected_range.is_some() {
            let mut seen = BTreeSet::new();
            candidates =
                fetch_slug_candidates(id, loader, mc_version, client, &mut seen, &cancel).await?;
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

/// 只安装已核实的前置，在提交前复核原体检约束与下载文件的实际模组身份。
pub async fn apply_missing_deps_zero_ai(
    target: ModApplyTarget,
    plan: MissingDepResolutionPlan,
    cancel: CancellationToken,
) -> DmcResult<ModMutationResult> {
    apply_missing_deps_zero_ai_with_call_id(target, plan, None, cancel).await
}

/// 安装已核实前置并向任务中心进度帧透传可选命令 `call_id`。
pub async fn apply_missing_deps_zero_ai_with_call_id(
    target: ModApplyTarget,
    plan: MissingDepResolutionPlan,
    call_id: Option<String>,
    cancel: CancellationToken,
) -> DmcResult<ModMutationResult> {
    let files = plan
        .ready_to_install
        .iter()
        .map(|item| item.file.clone())
        .collect();
    apply_staged(
        target,
        files,
        "install_missing_deps",
        "mod.install_missing_deps",
        call_id,
        BTreeMap::new(),
        cancel,
        move |target, files| {
        let report = inspect_instance(&target.inspection)?;
        for (item, (path, _)) in plan.ready_to_install.iter().zip(files) {
            let valid = report.anomalies.iter().any(|a| matches!(a,
                InspectionAnomaly::MissingDependency { target_mod_id, is_virtual_env: false, intersected_range: Some(range), .. }
                if target_mod_id == &item.mod_id && range == &item.required_range));
            let parent_dir = path
                .parent()
                .ok_or_else(|| DmcError::invalid_params("Invalid staged dependency path"))?
                .to_path_buf();
            let verified = inspect_instance(&InspectInstanceRequest {
                mods_dir: parent_dir,
                ..target.inspection.clone()
            })?;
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
    let alias_version = jar.provided_versions.get(&item.mod_id);
    let target_norm = normalize_mod_id(&item.mod_id);
    let loader = jar.loader.unwrap_or(LoaderKind::Fabric);
    let eqs = known_equivalents(loader, &item.mod_id);
    jar.classification == JarClassification::Parsed
        && (jar.mods.iter().any(|module| {
            if module.mod_id == item.mod_id {
                item.required_range.matches(&module.version)
            } else if module.provides.contains(&item.mod_id) {
                item.required_range
                    .matches(alias_version.unwrap_or(&module.version))
            } else if normalize_mod_id(&module.mod_id) == target_norm {
                item.required_range.matches(&module.version)
            } else {
                eqs.iter()
                    .any(|&eq| normalize_mod_id(eq) == normalize_mod_id(&module.mod_id))
                    && item.required_range.matches(&module.version)
            }
        }) || jar.nested_mods.iter().any(|nested| provides(nested, item)))
}

#[cfg(test)]
#[path = "mods_resolver_tests.rs"]
mod tests;
