//! 解析模组下载来源，校验文件元数据与游戏版本兼容性。

use reqwest::Url;

use crate::commands::schema_gui::InstallModParams;
use crate::commands::Invocation;
use crate::content::mods::mod_rel;
use crate::content::search::modrinth::{file_hash, primary_file, ModrinthVersion};
use crate::{DmcError, DmcResult, GameSpec, HashSpec};

/// 下载、核验并登记单个模组所需的元数据。
pub(super) struct ResolvedModDownload {
    /// 下载地址。
    pub(super) url: String,
    /// 安装到 mods 目录的文件名。
    pub(super) file_name: String,
    /// 下载器支持的主摘要。
    pub(super) primary_hash: Option<HashSpec>,
    /// 可选的 SHA-256 摘要。
    pub(super) sha256: Option<String>,
    /// 可选的 SHA-1 摘要。
    pub(super) sha1: Option<String>,
    /// 可选的 SHA-512 摘要。
    pub(super) sha512: Option<String>,
    /// 可选的预期字节数。
    pub(super) expected_size: Option<u64>,
}

/// 校验直链或解析适用于目标游戏配置的 Modrinth JAR。
pub(super) async fn resolve_mod_download(
    ctx: &Invocation<'_>,
    p: &InstallModParams,
    game: &GameSpec,
) -> DmcResult<ResolvedModDownload> {
    if let Some(raw_url) = p
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed = Url::parse(raw_url)
            .map_err(|_| DmcError::invalid_params("download_url 不是合法 URL。"))?;
        let is_loopback = matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "::1" | "[::1]" | "localhost")
        );
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || !(parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback))
        {
            return Err(DmcError::invalid_params(
                "download_url 必须是不含凭据的 HTTPS 地址（或本机回环测试地址）。",
            ));
        }
        let file_name = p
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| n.to_ascii_lowercase().ends_with(".jar") && mod_rel(n).is_ok())
            .ok_or_else(|| DmcError::invalid_params("直链安装必须提供合法的 .jar 文件名。"))?
            .to_owned();
        let sha256 = parse_hex_opt(p.expected_sha256.as_deref(), 64, "expected_sha256")?;
        let sha1 = parse_hex_opt(p.expected_sha1.as_deref(), 40, "expected_sha1")?;
        let sha512 = parse_hex_opt(p.expected_sha512.as_deref(), 128, "expected_sha512")?;
        if sha256.is_none() && sha1.is_none() && sha512.is_none() {
            return Err(DmcError::invalid_params(
                "直链安装必须提供 expected_sha256、expected_sha1 或 expected_sha512 之一。",
            ));
        }
        let primary_hash = sha256
            .clone()
            .map(HashSpec::Sha256)
            .or_else(|| sha1.clone().map(HashSpec::Sha1));
        return Ok(ResolvedModDownload {
            url: raw_url.to_owned(),
            file_name,
            primary_hash,
            sha256,
            sha1,
            sha512,
            expected_size: None,
        });
    }

    let proj = p
        .project_id_or_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DmcError::invalid_params("请提供 project_id_or_slug 或 download_url。"))?;
    let version_id = p
        .version_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let versions = if let Some(vid) = version_id {
        // 优先命中详情抽屉刚拉取的兼容版本缓存，实现点击「安装」0ms 零额外元数据请求。
        if let Some(cached) = ctx
            .core()
            .peek_cached_modrinth_versions(
                proj,
                &[game.loader],
                std::slice::from_ref(&game.mc_version),
            )
            .await
            .filter(|list| list.iter().any(|v| v.id == vid))
        {
            cached
        } else {
            ctx.core()
                .list_modrinth_versions_cached(proj, &[], &[], ctx.cancel.clone())
                .await?
        }
    } else {
        ctx.core()
            .list_modrinth_versions_cached(
                proj,
                &[game.loader],
                std::slice::from_ref(&game.mc_version),
                ctx.cancel.clone(),
            )
            .await?
    };
    let selected = select_version(&versions, version_id, game)?;
    let file = primary_file(selected)
        .ok_or_else(|| DmcError::invalid_params("该发布版本缺少唯一可安全下载的主 JAR 文件。"))?;
    let (sha256, sha1, sha512) = (
        file_hash(file, "sha256", 64).map(str::to_owned),
        file_hash(file, "sha1", 40).map(str::to_owned),
        file_hash(file, "sha512", 128).map(str::to_owned),
    );
    let primary_hash = sha256
        .clone()
        .map(HashSpec::Sha256)
        .or_else(|| sha1.clone().map(HashSpec::Sha1));
    Ok(ResolvedModDownload {
        url: file.url.clone(),
        file_name: file.filename.clone(),
        primary_hash,
        sha256,
        sha1,
        sha512,
        expected_size: Some(file.size),
    })
}

/// 选择发布版本；显式 ID 仍须匹配安装目标的加载器和游戏版本。
pub(super) fn select_version<'a>(
    versions: &'a [ModrinthVersion],
    version_id: Option<&str>,
    game: &GameSpec,
) -> DmcResult<&'a ModrinthVersion> {
    let supports = |version: &&ModrinthVersion| version.supports(game.loader, &game.mc_version);
    if let Some(id) = version_id {
        let version = versions
            .iter()
            .find(|version| version.id == id)
            .ok_or_else(|| DmcError::not_found("未找到指定的 Modrinth 发布版本。"))?;
        return if supports(&version) {
            Ok(version)
        } else {
            Err(DmcError::invalid_params(
                "指定的 Modrinth 版本与目标游戏版本或加载器不兼容。",
            ))
        };
    }
    versions
        .iter()
        .find(supports)
        .ok_or_else(|| DmcError::not_found("该项目暂无兼容当前实例加载器与游戏版本的发布。"))
}

fn parse_hex_opt(raw: Option<&str>, len: usize, field: &str) -> DmcResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() != len || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DmcError::invalid_params(format!(
            "{field} 必须是 {len} 位十六进制哈希。"
        )));
    }
    Ok(Some(trimmed.to_ascii_lowercase()))
}
