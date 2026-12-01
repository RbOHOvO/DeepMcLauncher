//! 模组体检的节点定位、结构化异常定义与外层 JAR 受影响集合收集。

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::LoaderKind;

use super::{JarSource, VersionRange};

/// 参与依赖关系的实体模组或虚拟环境能力。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ModLocation {
    /// 节点 ID。通过别名命中时仍保留实际提供方的 ID。
    pub mod_id: String,
    /// 模组、别名或环境能力的版本。
    pub version: String,
    /// 实体模组所在 JAR。
    pub source: Option<JarSource>,
    /// 是否为虚拟环境能力。
    pub is_virtual: bool,
}

/// 玩家可定位的体检异常，按 `kind` 序列化为机器可读类型。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InspectionAnomaly {
    /// JAR 损坏或扫描超出硬预算。
    CorruptedJar {
        /// 受影响的外层 JAR。
        source: JarSource,
        /// 损坏或超限原因。
        reason: String,
    },
    /// JAR 描述文件所属加载器与实例不兼容。
    WrongLoader {
        /// JAR 所在位置。
        source: JarSource,
        /// 识别出的加载器。
        detected: LoaderKind,
        /// 实例使用的加载器。
        expected: LoaderKind,
    },
    /// 多个不同来源声明相同模组 ID。
    DuplicateModId {
        /// 重复的模组 ID。
        mod_id: String,
        /// 冲突的来源。
        sources: Vec<ModLocation>,
    },
    /// 必选能力缺失，合并所有依赖方的区间要求。
    MissingDependency {
        /// 缺失的能力 ID。
        target_mod_id: String,
        /// 环境能力不可作为自动安装前置的候选。
        is_virtual_env: bool,
        /// 要求此能力的模组位置。
        required_by: Vec<ModLocation>,
        /// 依赖方声明的原始版本区间。
        required_ranges: Vec<String>,
        /// 全部区间的非空交集，无法解析或交集为空时缺省。
        intersected_range: Option<VersionRange>,
        /// 同槽位可任选其一安装的替代前置模组 ID（如 Quilt 任选数组或兼容替换族）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        alternatives: Vec<String>,
    },
    /// 存在所需能力，但已有版本无一满足要求。
    VersionMismatch {
        /// 所需能力 ID。
        target_mod_id: String,
        /// 声明依赖的模组位置。
        required_by: ModLocation,
        /// 原始版本要求。
        required_range: String,
        /// 实际已安装的能力及版本。
        found: Vec<ModLocation>,
        /// 纠偏提示。
        hint: String,
    },
    /// 当前版本命中声明的冲突区间。
    Conflict {
        /// 声明冲突关系的模组位置。
        declared_by: ModLocation,
        /// 冲突能力 ID。
        target_mod_id: String,
        /// 原始冲突版本区间。
        range: String,
        /// 命中冲突区间的已安装能力。
        found: Vec<ModLocation>,
    },
    /// 加载顺序边构成闭环。
    OrderingCycle {
        /// 按边顺序列出的环路节点，末尾重复起点。
        cycle: Vec<ModLocation>,
    },
}

impl InspectionAnomaly {
    /// 收集异常涉及的外层 JAR，供紧凑视图筛选健康模组。
    pub(super) fn collect_affected<'a>(&'a self, affected: &mut BTreeSet<&'a str>) {
        let locations = match self {
            Self::CorruptedJar { source, .. } | Self::WrongLoader { source, .. } => {
                affected.insert(&source.file_name);
                return;
            }
            Self::DuplicateModId { sources, .. } => sources,
            Self::MissingDependency { required_by, .. } => required_by,
            Self::VersionMismatch {
                required_by, found, ..
            }
            | Self::Conflict {
                declared_by: required_by,
                found,
                ..
            } => {
                if let Some(source) = &required_by.source {
                    affected.insert(&source.file_name);
                }
                found
            }
            Self::OrderingCycle { cycle } => cycle,
        };
        for node in locations {
            if let Some(source) = &node.source {
                affected.insert(&source.file_name);
            }
        }
    }
}
