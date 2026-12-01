//! Forge / NeoForge 安装器客户端处理器规划与受控异步执行器。
//!
//! 负责为现代 Forge（1.13+）与 NeoForge（20.x–26.x）规划并执行 `install_profile.json`
//! 中的客户端修补步骤，支持 `verify_hashes` 全量校验损坏产物自动修复与 0ms 幂等跳过。

mod planning;
#[path = "installer_profile.rs"]
mod profile;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostOs;
use crate::mc::manifest::VersionJson;
use crate::mc::pool::SharedPool;
use crate::storage::locks::validate_version_segment;
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::types::{DownloadItem, LoaderKind};

use super::forge::FORGE_MAVEN_BASE_URL;
use super::installer_cache::{read_jar_main_class, stamp_is_valid, write_stamp};
#[cfg(test)]
use super::installer_verify::step_outputs_intact;
use super::installer_verify::{
    collect_known_library_sha1s, processor_outputs_need_repair, step_outputs_intact_async,
};
pub use super::installer_verify::{
    fetch_official_installer_spec, verify_installer_archive, verify_installer_archive_sync,
    ResolvedLoaderPatch, VerifiedInstallerSpec,
};
use super::neoforge::NEOFORGE_MAVEN_BASE_URL;
use profile::{
    collect_missing_profile_libraries, extract_embedded_maven, extract_legacy_universal,
    read_zip_entry_opt, run_single_processor, InstallProfile, MAX_INSTALL_PROFILE_BYTES,
};

const PROCESSOR_TIMEOUT: Duration = Duration::from_secs(180);

/// 单个待执行的 Forge / NeoForge 客户端安装处理器步骤。
#[derive(Debug, Clone)]
pub struct ProcessorStep {
    /// 处理器显示标识（Maven 坐标）。
    pub label: String,
    /// 处理器主 JAR 在共享池中的绝对路径。
    pub jar_path: PathBuf,
    /// 处理器完整 `-cp` 类路径列表（包含主 JAR 与全部依赖）。
    pub classpath: Vec<PathBuf>,
    /// 已完成 `{KEY}` 与 `[maven]` 替换的命令行参数。
    pub args: Vec<String>,
    /// 处理器声明的 `(输出文件绝对路径, 预期 SHA-1)` 核验表。
    pub outputs: Vec<(PathBuf, String)>,
    /// 命令行参数（`--output`/`--slim`/`--extra`）产出的全部共享池文件路径（含无显式 SHA-1 的 JAR）。
    pub arg_outputs: Vec<PathBuf>,
}

/// Forge / NeoForge 安装器后处理规划结果（含待补齐下载项与客户端处理器步骤）。
#[derive(Debug)]
pub struct InstallerPostProcessPlan {
    /// 需要经 `MultiSourceDownloader` 下载补齐的处理器依赖与 Mojang 映射文件。
    pub download_items: Vec<DownloadItem>,
    /// 需按序执行的客户端处理器列表（若已完成或为经典旧版则为空）。
    pub steps: Vec<ProcessorStep>,
    /// 解包自安装器内 `/data/*` 的临时目录（执行结束后自动清理）。
    pub temp_dir: Option<PathBuf>,
    /// 处理器生成的核心产物绝对路径，用于执行后验收与幂等标记。
    pub expected_outputs: Vec<PathBuf>,
    /// 清单已知库文件的预期 SHA-1 表。
    pub known_sha1s: BTreeMap<PathBuf, String>,
    /// 处理器产物所在的共享公共池句柄。
    pub pool: SharedPool,
    /// 共享池内完成标记文件路径。
    pub stamp_path: PathBuf,
}

impl InstallerPostProcessPlan {
    /// 若无需下载额外处理器依赖且无需执行任何处理器步骤，则返回 `true`。
    pub fn is_noop(&self) -> bool {
        self.download_items.is_empty() && self.steps.is_empty()
    }
}

impl Drop for InstallerPostProcessPlan {
    fn drop(&mut self) {
        if let Some(ref dir) = self.temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// 检查安装器 ZIP、解包内嵌 `maven/` 制品，并规划待下载依赖与客户端处理器步骤（默认不强制全量重算已有完成标记哈希）。
pub fn prepare_installer_plan(
    installer_path: &Path,
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
    version: &VersionJson,
    pool: &SharedPool,
    data_root: &Path,
) -> DmcResult<InstallerPostProcessPlan> {
    prepare_installer_plan_with_options(
        installer_path,
        loader,
        mc_version,
        loader_version,
        version,
        pool,
        data_root,
        false,
    )
}

/// 检查安装器 ZIP 并规划处理器步骤：`verify_hashes = true` 时忽略单纯非空完成标记，按清单摘要与 JAR 结构全量核验产物。
#[allow(clippy::too_many_arguments)]
pub fn prepare_installer_plan_with_options(
    installer_path: &Path,
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
    version: &VersionJson,
    pool: &SharedPool,
    data_root: &Path,
    verify_hashes: bool,
) -> DmcResult<InstallerPostProcessPlan> {
    validate_version_segment(mc_version)?;
    validate_version_segment(loader_version)?;
    let stamp_path = pool
        .libraries_dir()
        .join(".dmc-installer-stamps")
        .join(format!("{loader}-{mc_version}-{loader_version}.ok"));

    let (file, _) = open_regular_nofollow(installer_path)?;
    let mut archive = ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|err| DmcError::invalid_params(format!("无法读取加载器安装器 ZIP: {err}")))?;

    // 解包安装器内嵌的 `maven/` 制品（`verify_hashes` 时核对 SHA-256 修复损坏文件）。
    extract_embedded_maven(&mut archive, pool, verify_hashes)?;

    let Some(profile_bytes) = read_zip_entry_opt(
        &mut archive,
        "install_profile.json",
        MAX_INSTALL_PROFILE_BYTES,
    )?
    else {
        return Ok(empty_plan(pool, stamp_path));
    };
    let profile: InstallProfile = serde_json::from_slice(&profile_bytes)
        .map_err(|err| DmcError::invalid_params(format!("install_profile.json 解析失败: {err}")))?;

    if profile.processors.is_empty() {
        if let Some(ref legacy) = profile.install {
            extract_legacy_universal(&mut archive, legacy, pool)?;
        }
        return Ok(empty_plan(pool, stamp_path));
    }

    // 非全量校验模式下命中已完成标记且所有产出文件非空存在时，0ms 直接跳过。
    let stamp_ok = stamp_is_valid(&stamp_path);
    if !verify_hashes && stamp_ok {
        return Ok(empty_plan(pool, stamp_path));
    }

    let official_maven = match loader {
        LoaderKind::NeoForge => NEOFORGE_MAVEN_BASE_URL,
        _ => FORGE_MAVEN_BASE_URL,
    };

    // 收集清单与内嵌 `version.json` 中已知的库文件预期 SHA-1，供全量校验核对处理器输出。
    let ver_bytes = read_zip_entry_opt(&mut archive, "version.json", MAX_INSTALL_PROFILE_BYTES)?;
    let mut known_sha1s = collect_known_library_sha1s(&profile_bytes, ver_bytes.as_deref(), pool);

    let mut temp_dir = None;
    let data_map = planning::client_data(
        profile.data,
        installer_path,
        mc_version,
        pool,
        &mut archive,
        data_root,
        &mut temp_dir,
    )?;
    let mut download_items =
        collect_missing_profile_libraries(&profile.libraries, pool, official_maven, verify_hashes)?;
    let mappings = planning::plan_mappings(
        version,
        &data_map,
        pool,
        verify_hashes,
        &mut known_sha1s,
        &mut download_items,
    );
    let (steps, expected_set) = planning::client_steps(
        profile.processors,
        &data_map,
        pool,
        mappings.as_deref(),
        &mut known_sha1s,
    )?;

    if verify_hashes
        && download_items.is_empty()
        && !processor_outputs_need_repair(pool, &steps, &expected_set, &known_sha1s, stamp_ok)
    {
        if let Some(dir) = temp_dir.take() {
            let _ = std::fs::remove_dir_all(dir.path());
        }
        return Ok(empty_plan(pool, stamp_path));
    }
    Ok(InstallerPostProcessPlan {
        download_items,
        steps,
        temp_dir: temp_dir.map(|dir| dir.path().to_owned()),
        expected_outputs: expected_set.into_iter().collect(),
        known_sha1s,
        pool: pool.clone(),
        stamp_path,
    })
}

/// 按顺序通过指定 Java 运行客户端安装处理器，全部成功后原子写入幂等完成标记。
pub async fn execute_installer_processors(
    plan: &InstallerPostProcessPlan,
    java_path: &Path,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    if plan.steps.is_empty() {
        return Ok(());
    }
    for out in &plan.expected_outputs {
        if let Some(parent) = out.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }

    let cp_sep = match HostOs::current() {
        HostOs::Windows => ";",
        HostOs::MacOs | HostOs::Linux => ":",
    };
    for step in &plan.steps {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("加载器处理器执行已取消。"));
        }
        if step_outputs_intact_async(&plan.pool, step, &plan.known_sha1s).await? {
            continue;
        }
        let jar_for_manifest = step.jar_path.clone();
        let main_class =
            tokio::task::spawn_blocking(move || read_jar_main_class(&jar_for_manifest))
                .await
                .map_err(|err| DmcError::internal(format!("读取处理器清单异常: {err}")))??;
        let cp = step
            .classpath
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(cp_sep);

        run_single_processor(java_path, &cp, &main_class, step, PROCESSOR_TIMEOUT, cancel).await?;

        if (!step.outputs.is_empty() || !step.arg_outputs.is_empty())
            && !step_outputs_intact_async(&plan.pool, step, &plan.known_sha1s).await?
        {
            return Err(DmcError::hash_mismatch(format!(
                "加载器处理器 {} 输出文件校验失败。",
                step.label
            )));
        }
    }

    let (pool, stamp, expected_outs, known) = (
        plan.pool.clone(),
        plan.stamp_path.clone(),
        plan.expected_outputs.clone(),
        plan.known_sha1s.clone(),
    );
    tokio::task::spawn_blocking(move || write_stamp(&pool, &stamp, &expected_outs, &known))
        .await
        .map_err(|err| DmcError::internal(format!("写入处理器完成标记异常: {err}")))?
}

fn empty_plan(pool: &SharedPool, stamp_path: PathBuf) -> InstallerPostProcessPlan {
    InstallerPostProcessPlan {
        download_items: Vec::new(),
        steps: Vec::new(),
        temp_dir: None,
        expected_outputs: Vec::new(),
        known_sha1s: BTreeMap::new(),
        pool: pool.clone(),
        stamp_path,
    }
}

#[cfg(test)]
#[path = "installer_runner_tests.rs"]
mod tests;
