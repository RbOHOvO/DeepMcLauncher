//! macOS 旧版 JNA（`5.x <= 5.12.*`）原生断言崩溃自动兼容补丁。
//!
//! MC 1.17–1.20.4 清单声明的 `net.java.dev.jna:{jna,jna-platform}:5.8–5.12` 在现代 macOS 上
//! 加载原生库报错时会因 `dispatch.c:74` 的 `snprintf` 缓冲区截断断言触发 `SIGABRT`。
//! 本模块在 macOS 启动与资源池校验阶段自动补齐并替换为 Mojang 官方 `5.14.0`（与 MC 1.20.5+/1.21.1 同源）。

use std::collections::HashSet;
use std::path::PathBuf;

use crate::error::DmcResult;
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::manifest::{RuleContext, VersionJson};
use crate::mc::pool::SharedPool;
use crate::types::{AssetKind, DownloadItem, HashSpec};

/// macOS 兼容替代的目标 JNA 库元信息（源自 Mojang 官方版本清单）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacOsJnaPatch {
    /// 替换后的完整 Maven 坐标。
    pub coord: &'static str,
    /// `pool/libraries/` 下的相对路径。
    pub rel_path: &'static str,
    /// Mojang 官方库下载地址（可由下载器自动切换镜像）。
    pub url: &'static str,
    /// 官方文件 SHA-1 校验值。
    pub sha1: &'static str,
    /// 官方文件精确字节长度。
    pub size: u64,
}

/// Mojang 官方 `net.java.dev.jna:jna:5.14.0` 补丁规格。
pub const JNA_5_14_0: MacOsJnaPatch = MacOsJnaPatch {
    coord: "net.java.dev.jna:jna:5.14.0",
    rel_path: "net/java/dev/jna/jna/5.14.0/jna-5.14.0.jar",
    url: "https://libraries.minecraft.net/net/java/dev/jna/jna/5.14.0/jna-5.14.0.jar",
    sha1: "67bf3eaea4f0718cb376a181a629e5f88fa1c9dd",
    size: 1_878_533,
};

/// Mojang 官方 `net.java.dev.jna:jna-platform:5.14.0` 补丁规格。
pub const JNA_PLATFORM_5_14_0: MacOsJnaPatch = MacOsJnaPatch {
    coord: "net.java.dev.jna:jna-platform:5.14.0",
    rel_path: "net/java/dev/jna/jna-platform/5.14.0/jna-platform-5.14.0.jar",
    url: "https://libraries.minecraft.net/net/java/dev/jna/jna-platform/5.14.0/jna-platform-5.14.0.jar",
    sha1: "28934d48aed814f11e4c584da55c49fa7032b31b",
    size: 1_369_287,
};

/// 判断给定 Maven 坐标是否为 macOS 下会触发 `dispatch.c:74` 断言的 JNA `5.x <= 5.12.*`。
pub fn patch_for_macos_jna_coord(coord: &str) -> Option<MacOsJnaPatch> {
    let base = coord.split('@').next().unwrap_or(coord);
    let mut parts = base.split(':');
    let group = parts.next()?;
    let artifact = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || group != "net.java.dev.jna" {
        return None;
    }
    let patch = match artifact {
        "jna" => JNA_5_14_0,
        "jna-platform" => JNA_PLATFORM_5_14_0,
        _ => return None,
    };
    let mut ver_nums = version.split('.');
    let major: u32 = ver_nums.next()?.parse().ok()?;
    let minor_raw = ver_nums.next()?;
    let minor: u32 = minor_raw
        .split(['-', '+'])
        .next()
        .unwrap_or(minor_raw)
        .parse()
        .ok()?;
    (major == 5 && minor <= 12).then_some(patch)
}

/// 在 macOS 下为清单中受影响的旧版 JNA 枚举对应的 `5.14.0` 下载条目（其他平台返回空列表）。
pub fn macos_jna_override_download_items(
    version: &VersionJson,
    pool: &SharedPool,
    rule_ctx: &RuleContext,
) -> DmcResult<Vec<DownloadItem>> {
    if !matches!(rule_ctx.platform.os, HostOs::MacOs) {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for lib in version.active_libraries(rule_ctx) {
        let Some(patch) = patch_for_macos_jna_coord(&lib.name) else {
            continue;
        };
        if !seen.insert(patch.rel_path) {
            continue;
        }
        items.push(DownloadItem {
            url: patch.url.to_owned(),
            asset_kind: AssetKind::Library,
            dest_path: pool.library_path(patch.rel_path)?,
            hash: Some(HashSpec::Sha1(patch.sha1.to_owned())),
            expected_size: Some(patch.size),
            allow_mirrors: true,
        });
    }
    Ok(items)
}

/// 检查公共池中缺失或未通过 SHA-1 校验的 macOS JNA `5.14.0` 补丁文件。
pub fn collect_missing_macos_jna_items(
    version: &VersionJson,
    pool: &SharedPool,
    host: HostPlatform,
) -> DmcResult<Vec<DownloadItem>> {
    let ctx = RuleContext::for_platform(host);
    let items = macos_jna_override_download_items(version, pool, &ctx)?;
    Ok(items
        .into_iter()
        .filter(|item| {
            let expected_sha1 = match item.hash.as_ref() {
                Some(HashSpec::Sha1(s)) => Some(s.as_str()),
                _ => None,
            };
            !pool.verify_file(&item.dest_path, item.expected_size, expected_sha1, true)
        })
        .collect())
}

/// 在 macOS 拼装类路径时，若对应 `5.14.0` JAR 已存在于公共池内，返回替换后的路径。
pub fn resolve_macos_jna_override_path(
    host: HostPlatform,
    pool: &SharedPool,
    coord: &str,
) -> Option<PathBuf> {
    if !matches!(host.os, HostOs::MacOs) {
        return None;
    }
    let patch = patch_for_macos_jna_coord(coord)?;
    let path = pool.library_path(patch.rel_path).ok()?;
    pool.open_pool_file(&path).is_some().then_some(path)
}

/// 解析类路径库路径：在 macOS 且公共池已有 JNA 5.14.0 时自动替换，否则回退调用方提供的默认路径。
pub fn resolve_library_or_macos_jna(
    host: HostPlatform,
    pool: &SharedPool,
    coord: &str,
    default_path: impl FnOnce() -> DmcResult<PathBuf>,
) -> DmcResult<PathBuf> {
    match resolve_macos_jna_override_path(host, pool, coord) {
        Some(patched) => Ok(patched),
        None => default_path(),
    }
}
