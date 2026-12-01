//! 模组 ID 规范化、内置语言提供方识别与可互换前置能力族映射。
//!
//! 用于减少“同模组不同拼写 / 多选其一兼容替换 / 加载器内置语言提供方”导致的缺失前置误报，
//! 并在多个独立前置均可满足需求时向调用方暴露可挑选的 `alternatives` 列表。

use crate::types::LoaderKind;

/// 统一比较模组 ID 时忽略大小写并将 `-` 归一为 `_`。
pub(crate) fn normalize_mod_id(id: &str) -> String {
    id.trim().to_ascii_lowercase().replace('-', "_")
}

/// 判断是否为 Forge / NeoForge 加载器内置的语言提供方（非可下载模组）。
pub(crate) fn is_builtin_language_provider(id: &str) -> bool {
    matches!(
        normalize_mod_id(id).as_str(),
        "javafml" | "lowcodefml" | "fmlonly" | "mclanguage"
    )
}

/// 返回在指定加载器下与 `id` 属于同一 ABI/API 兼容替换族的模组 ID（含自身）。
///
/// 仅收录社区公认的可直接互换实现，绝不混入 API 不兼容的模组（如 JEI 与 REI）。
pub(crate) fn known_equivalents(loader: LoaderKind, id: &str) -> &'static [&'static str] {
    match (loader, normalize_mod_id(id).as_str()) {
        // Fabric API 生态：Fabric 历史上存在 `fabric` 旧 ID 与 `fabric-api` 现行 ID；
        // Quilt 下可由 QFAPI/QSL 满足；Forge/NeoForge（Connector）下可由 Forgified Fabric API 满足。
        (LoaderKind::Fabric, "fabric" | "fabric_api") => &["fabric-api", "fabric"],
        (LoaderKind::Quilt, "fabric" | "fabric_api" | "quilted_fabric_api" | "qsl") => {
            &["quilted_fabric_api", "fabric-api", "fabric", "qsl"]
        }
        (
            LoaderKind::Forge | LoaderKind::NeoForge,
            "fabric" | "fabric_api" | "forgified_fabric_api",
        ) => &["forgified_fabric_api", "fabric-api", "fabric"],

        // Sodium 渲染引擎兼容替换族
        (
            LoaderKind::Forge | LoaderKind::NeoForge,
            "sodium" | "embeddium" | "rubidium" | "xenon",
        ) => &["embeddium", "sodium", "rubidium", "xenon"],
        (LoaderKind::Fabric | LoaderKind::Quilt, "sodium" | "embeddium") => {
            &["sodium", "embeddium"]
        }

        // Iris / Oculus 光影核心替换族
        (LoaderKind::Forge | LoaderKind::NeoForge, "iris" | "oculus") => &["oculus", "iris"],
        (LoaderKind::Fabric | LoaderKind::Quilt, "iris" | "oculus") => &["iris", "oculus"],

        // Cloth Config 历史多 ID 别名
        (_, "cloth_config" | "cloth_config2" | "cloth_config_2") => {
            &["cloth-config", "cloth-config2", "cloth_config"]
        }

        // Architectury API 别名
        (_, "architectury" | "architectury_api") => &["architectury", "architectury-api"],

        _ => &[],
    }
}

/// 当缺失前置属于“多项目可任选其一”的兼容族时，返回除自身外的可替代项目列表。
///
/// 纯拼写/历史别名（如 Fabric 下的 `fabric` → `fabric-api`、Cloth Config、Architectury）
/// 仅对应同一项目，不视为多选歧义，交由 `canonical_modrinth_slugs` 唯一定位。
pub(crate) fn selectable_alternatives(loader: LoaderKind, id: &str) -> Vec<String> {
    let norm = normalize_mod_id(id);
    let group: &[&str] = match (loader, norm.as_str()) {
        (LoaderKind::Quilt, "fabric" | "fabric_api" | "quilted_fabric_api" | "qsl") => {
            &["quilted_fabric_api", "fabric-api"]
        }
        (
            LoaderKind::Forge | LoaderKind::NeoForge,
            "sodium" | "embeddium" | "rubidium" | "xenon",
        ) => &["embeddium", "sodium", "rubidium"],
        (LoaderKind::Forge | LoaderKind::NeoForge, "iris" | "oculus") => &["oculus", "iris"],
        _ => &[],
    };
    group
        .iter()
        .filter(|&&candidate| normalize_mod_id(candidate) != norm)
        .map(|&candidate| candidate.to_owned())
        .collect()
}

/// 将模组 ID 映射为可用于 Modrinth 精确查询的规范 slug 列表（去重保序）。
pub(crate) fn canonical_modrinth_slugs(loader: LoaderKind, id: &str) -> Vec<String> {
    let mut slugs = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !slugs.contains(&candidate) {
            slugs.push(candidate);
        }
    };
    let norm = normalize_mod_id(id);
    match (loader, norm.as_str()) {
        (LoaderKind::Fabric, "fabric" | "fabric_api") => push_unique("fabric-api".into()),
        (LoaderKind::Quilt, "quilted_fabric_api" | "qsl") => push_unique("qsl".into()),
        (LoaderKind::Forge | LoaderKind::NeoForge, "forgified_fabric_api") => {
            push_unique("forgified-fabric-api".into());
        }
        (_, "cloth_config" | "cloth_config2" | "cloth_config_2") => {
            push_unique("cloth-config".into());
        }
        (_, "architectury" | "architectury_api") => push_unique("architectury-api".into()),
        _ => {}
    }
    push_unique(id.to_owned());
    push_unique(id.replace('_', "-"));
    slugs
}
