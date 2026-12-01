//! 本地整合包解析与安全解包引擎（支持 Modrinth `.mrpack`、CurseForge、MCBBS/PCL、MultiMC/Prism）。
//!
//! 严格防 Zip Slip 与防解压炸弹（单文件上限 512 MiB、总解压上限 4 GiB、条目上限 20,000、拒绝软链与 `.dmc`/`instance.toml` 覆写），
//! 为 `instance.import` 事务与桌面拖放预检提供统一强类型结构。

mod export;
#[cfg(test)]
mod export_tests;
mod extract;
mod parsers;
mod parsers_extra;

#[cfg(test)]
mod tests;

use std::io::BufReader;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::types::LoaderKind;

pub use export::{
    export_instance_modpack, export_instance_modpack_with_call_id, ModpackExportFormat,
    ModpackExportOptions, ModpackExportReport,
};
pub use extract::{extract_modpack_overrides, validate_pack_rel_path};

/// 识别出的整合包归档格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModpackFormat {
    /// Modrinth 标准 `.mrpack` 格式（`modrinth.index.json`）。
    Modrinth,
    /// CurseForge 整合包（`manifest.json`）。
    Curseforge,
    /// MCBBS / PCL / HMCL 通用格式（`mcbbs.packmeta`）。
    Mcbbs,
    /// MultiMC / Prism Launcher 格式（`mmc-pack.json`）。
    Multimc,
}

impl ModpackFormat {
    /// 面向界面展示的简短格式名。
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Modrinth => "Modrinth (.mrpack)",
            Self::Curseforge => "CurseForge (.zip)",
            Self::Mcbbs => "MCBBS / PCL (.zip)",
            Self::Multimc => "MultiMC / Prism (.zip)",
        }
    }
}

/// 整合包清单声明的单个远端下载文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModpackRemoteFile {
    /// 目标实例内的受检相对路径（如 `mods/sodium.jar`）。
    pub rel_path: String,
    /// 候选 HTTPS 下载地址列表（按优先级排列）。
    pub urls: Vec<String>,
    /// 期望文件字节数（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    /// 期望 SHA-1 摘要（十六进制小写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    /// 期望 SHA-512 摘要（十六进制小写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
}

/// 解析整合包归档后得到的只读摘要与元数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModpackPreview {
    /// 识别出的整合包格式。
    pub format: ModpackFormat,
    /// 整合包建议版本名称。
    pub name: String,
    /// 整合包版本号（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 整合包简介（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 整合包作者（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// 目标 Minecraft 版本号。
    pub mc_version: String,
    /// 目标模组加载器类型。
    pub loader: LoaderKind,
    /// 目标模组加载器版本号（原版为空字符串）。
    pub loader_version: String,
    /// 可自动下载的远端文件数量。
    pub remote_file_count: usize,
    /// 压缩包内随附的本地覆盖文件数量。
    pub override_file_count: usize,
    /// 仅在 CurseForge 远端清单存在且未内置本地文件时记录需手工补齐条数。
    pub skipped_curseforge_files: usize,
}

/// 内部完整解析结果（含覆盖目录前缀与远端下载清单）。
#[derive(Clone, Debug)]
pub struct ParsedModpack {
    /// 面向界面和调用方的摘要信息。
    pub preview: ModpackPreview,
    /// 压缩包顶层包装前缀（无包装时为空字符串）。
    pub root_prefix: String,
    /// 按优先顺序应用的覆盖目录前缀列表（靠后者覆盖前者，例如 `["overrides/", "client-overrides/"]`）。
    pub override_prefixes: Vec<String>,
    /// 经路径与 URL 校验的远端文件下载列表。
    pub remote_files: Vec<ModpackRemoteFile>,
}

/// `instance.import` 完成后返回的导入汇总报告。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModpackImportReport {
    /// 新建正式实例 ID。
    pub instance_id: String,
    /// 新建正式实例展示名。
    pub name: String,
    /// 识别出的整合包格式。
    pub format: ModpackFormat,
    /// 目标 Minecraft 版本。
    pub mc_version: String,
    /// 目标模组加载器。
    pub loader: LoaderKind,
    /// 目标模组加载器版本。
    pub loader_version: String,
    /// 成功解压写入的覆盖文件数。
    pub extracted_files: usize,
    /// 成功下载校验的整合包远端文件数。
    pub downloaded_pack_files: usize,
    /// 成功下载的核心与资源文件数。
    pub downloaded_core_files: usize,
    /// 未能自动解析的 CurseForge 远端条目数（若存在则提示用户）。
    pub skipped_curseforge_files: usize,
    /// 所需推荐 Java 主版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_java_major: Option<u32>,
}

/// 只读探测本地整合包归档并返回完整解析计划（自动处理可选单层顶层目录包装，拒绝软链/重解析点）。
pub fn parse_modpack_archive(path: &Path) -> DmcResult<ParsedModpack> {
    let (file, _) = crate::storage::metadata_dir::open_regular_nofollow(path).map_err(|err| {
        if err.code == crate::error::ErrorCode::NotFound {
            DmcError::not_found("整合包文件不存在。")
        } else {
            err
        }
    })?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(|_| {
        DmcError::invalid_params("无法解析整合包：不是有效的 ZIP / .mrpack 压缩归档。")
    })?;
    let fallback_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("导入整合包")
        .to_owned();
    parsers::parse_archive(&mut archive, &fallback_name)
}

/// 仅返回面向 UI 展示的只读整合包摘要。
pub fn inspect_modpack_archive(path: &Path) -> DmcResult<ModpackPreview> {
    Ok(parse_modpack_archive(path)?.preview)
}
