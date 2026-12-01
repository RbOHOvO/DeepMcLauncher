//! 解析模组下载来源（Modrinth / CurseForge / BBSMC / 直链），校验文件元数据、第三方分发许可与游戏版本兼容性。

use reqwest::Url;
use serde_json::Value;

use crate::commands::schema_gui::InstallModParams;
use crate::commands::Invocation;
use crate::content::mods::mod_rel;
use crate::content::search::curseforge::{
    is_prefixed_curseforge_id, is_valid_curseforge_download_url,
};
use crate::content::search::modrinth::{file_hash, primary_file, ModrinthFile, ModrinthVersion};
use crate::{DmcError, DmcResult, GameSpec, HashSpec, LoaderKind};

/// 远端下载解析结果：可自动下载落盘，或返回网盘/外部页结构化指引。
pub(super) enum DownloadResolution {
    /// 可由启动器直链下载并提交事务。
    Download(ResolvedModDownload),
    /// 需打开外部页面由玩家手动下载。
    ManualDownload(Value),
}

/// 下载、核验并登记单个模组或资源包所需的元数据。
pub(super) struct ResolvedModDownload {
    /// 下载地址。
    pub(super) url: String,
    /// 安装目标文件名。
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
    /// 仅对受检 BBSMC 直链在源站未附带哈希时允许按下载流计算 SHA-256（Modrinth/CurseForge/直链恒为 `false`）。
    pub(super) allow_missing_hash: bool,
}

/// 判断调用参数是否指向 CurseForge 市场源。
pub(super) fn is_curseforge_source(source: Option<&str>, id_or_slug: &str) -> bool {
    source
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("curseforge"))
        || is_prefixed_curseforge_id(id_or_slug)
}

/// 校验直链或解析适用于目标游戏配置的 Modrinth / CurseForge / BBSMC JAR。
pub(super) async fn resolve_mod_download(
    ctx: &Invocation<'_>,
    p: &InstallModParams,
    game: &GameSpec,
) -> DmcResult<DownloadResolution> {
    if let Some(raw_url) = p
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return resolve_direct_url(raw_url, p).map(DownloadResolution::Download);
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

    if super::bbsmc_ops::is_bbsmc_source(p.source.as_deref(), proj) {
        return super::bbsmc_ops::resolve_bbsmc_mod_download(ctx, proj, version_id, game).await;
    }

    if is_curseforge_source(p.source.as_deref(), proj) {
        let mod_id = ctx
            .core()
            .resolve_curseforge_mod_id_cached(proj, ctx.cancel.clone())
            .await?;
        let versions = fetch_cf_versions_for_install(ctx, mod_id, version_id, game).await?;
        let selected = select_version(&versions, version_id, game)?;
        return resolve_curseforge_file(mod_id, selected, "mod", |name| {
            name.to_ascii_lowercase().ends_with(".jar") && mod_rel(name).is_ok()
        });
    }

    let versions = fetch_mr_versions_for_install(ctx, proj, version_id, game).await?;
    let selected = select_version(&versions, version_id, game)?;
    let file = primary_file(selected)
        .ok_or_else(|| DmcError::invalid_params("该发布版本缺少唯一可安全下载的主 JAR 文件。"))?;
    build_resolved_from_file(file).map(DownloadResolution::Download)
}

/// 两个安装命令共用这一分流点，先判断分发许可，再校验直链与摘要。
pub(super) fn resolve_curseforge_file(
    mod_id: u64,
    version: &ModrinthVersion,
    content_kind: &str,
    valid_name: impl Fn(&str) -> bool,
) -> DmcResult<DownloadResolution> {
    let file = version
        .files
        .iter()
        .find(|f| f.primary)
        .or_else(|| version.files.first());
    if !version.third_party_download_allowed || file.is_some_and(|file| file.url.trim().is_empty())
    {
        // 已核实的数字 ID 足以构造官方文件页，避免把第三方元数据中的任意网址交给浏览器。
        let project_page = format!("https://www.curseforge.com/projects/{mod_id}");
        let file_page = version
            .id
            .parse::<u64>()
            .ok()
            .map(|id| format!("{project_page}/files/{id}"));
        return Ok(DownloadResolution::ManualDownload(super::receipt::manual_download(
            "curseforge",
            content_kind,
            &format!("cf:{mod_id}"),
            version,
            file_page.as_deref(),
            &project_page,
            "作者已关闭第三方启动器直链分发。请在 CurseForge 官网下载该发布文件后进行本地导入。",
        )));
    }
    let file =
        file.ok_or_else(|| DmcError::invalid_params("该 CurseForge 版本缺少可用文件记录。"))?;
    if !valid_name(&file.filename) {
        return Err(DmcError::invalid_params(format!(
            "CurseForge 文件名不合法或类型不匹配：{}",
            file.filename
        )));
    }
    if !is_valid_curseforge_download_url(&file.url) {
        return Err(DmcError::invalid_params(
            "CurseForge 文件下载地址未通过安全域名核验。",
        ));
    }
    build_resolved_from_file(file).map(DownloadResolution::Download)
}

/// 构造来自已核验发布文件的下载描述；强制要求至少包含一种有效的 SHA-256 / SHA-512 / SHA-1 远端摘要。
pub(super) fn build_resolved_from_file(file: &ModrinthFile) -> DmcResult<ResolvedModDownload> {
    let (sha256, sha1, sha512) = (
        file_hash(file, "sha256", 64).map(str::to_owned),
        file_hash(file, "sha1", 40).map(str::to_owned),
        file_hash(file, "sha512", 128).map(str::to_owned),
    );
    if sha256.is_none() && sha1.is_none() && sha512.is_none() {
        return Err(DmcError::hash_mismatch(
            "市场发布文件缺少可核验的 SHA-256/SHA-512/SHA-1 摘要，已拒绝安装。",
        ));
    }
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
        allow_missing_hash: false,
    })
}

/// 查询 CurseForge 发布列表；当显式 `version_id` 不在首页 50 条内时，按数字 `file_id` 精准反查并校验 `mod_id` 归属。
pub(super) async fn fetch_cf_versions_with_file_fallback(
    ctx: &Invocation<'_>,
    mod_id: u64,
    loaders: &[LoaderKind],
    game_versions: &[String],
    version_id: Option<&str>,
) -> DmcResult<Vec<ModrinthVersion>> {
    let mut versions = ctx
        .core()
        .list_curseforge_versions_cached(mod_id, loaders, game_versions, ctx.cancel.clone())
        .await?;
    if let Some(vid) = version_id {
        if !versions.iter().any(|v| v.id == vid) {
            if let Some(file_id) = vid.parse::<u64>().ok().filter(|id| *id > 0) {
                if let Some(found) = ctx
                    .core()
                    .get_curseforge_file_version_cached(mod_id, file_id, ctx.cancel.clone())
                    .await?
                {
                    versions.push(found);
                }
            }
        }
    }
    Ok(versions)
}

async fn fetch_mr_versions_for_install(
    ctx: &Invocation<'_>,
    proj: &str,
    version_id: Option<&str>,
    game: &GameSpec,
) -> DmcResult<Vec<ModrinthVersion>> {
    if let Some(vid) = version_id {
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
            return Ok(cached);
        }
        ctx.core()
            .list_modrinth_versions_cached(proj, &[], &[], ctx.cancel.clone())
            .await
    } else {
        ctx.core()
            .list_modrinth_versions_cached(
                proj,
                &[game.loader],
                std::slice::from_ref(&game.mc_version),
                ctx.cancel.clone(),
            )
            .await
    }
}

async fn fetch_cf_versions_for_install(
    ctx: &Invocation<'_>,
    mod_id: u64,
    version_id: Option<&str>,
    game: &GameSpec,
) -> DmcResult<Vec<ModrinthVersion>> {
    if let Some(vid) = version_id {
        if let Some(cached) = ctx
            .core()
            .peek_cached_curseforge_versions(
                mod_id,
                &[game.loader],
                std::slice::from_ref(&game.mc_version),
            )
            .await
            .filter(|list| list.iter().any(|v| v.id == vid))
        {
            return Ok(cached);
        }
        fetch_cf_versions_with_file_fallback(ctx, mod_id, &[], &[], Some(vid)).await
    } else {
        ctx.core()
            .list_curseforge_versions_cached(
                mod_id,
                &[game.loader],
                std::slice::from_ref(&game.mc_version),
                ctx.cancel.clone(),
            )
            .await
    }
}

fn resolve_direct_url(raw_url: &str, p: &InstallModParams) -> DmcResult<ResolvedModDownload> {
    let parsed =
        Url::parse(raw_url).map_err(|_| DmcError::invalid_params("download_url 不是合法 URL。"))?;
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
    Ok(ResolvedModDownload {
        url: raw_url.to_owned(),
        file_name,
        primary_hash,
        sha256,
        sha1,
        sha512,
        expected_size: None,
        allow_missing_hash: false,
    })
}

/// 选择发布版本；显式 ID 仍须匹配安装目标的加载器和游戏版本。
pub(super) fn select_version<'a>(
    versions: &'a [ModrinthVersion],
    version_id: Option<&str>,
    game: &GameSpec,
) -> DmcResult<&'a ModrinthVersion> {
    let loader_str = game.loader.to_string();
    let supports = |version: &&ModrinthVersion| {
        let game_ok = if version.source == "bbsmc" && version.game_versions.is_empty() {
            true
        } else {
            version.game_versions.iter().any(|v| v == &game.mc_version)
        };
        let loader_ok = if matches!(version.source.as_str(), "curseforge" | "bbsmc")
            && version.loaders.is_empty()
        {
            true
        } else if version.source == "bbsmc" {
            version
                .loaders
                .iter()
                .any(|l| l.eq_ignore_ascii_case(&loader_str))
        } else {
            version.loaders.contains(&loader_str)
        };
        game_ok && loader_ok
    };
    if let Some(id) = version_id {
        let version = versions
            .iter()
            .find(|version| version.id == id)
            .ok_or_else(|| DmcError::not_found("未找到指定的远端发布版本。"))?;
        return if supports(&version) {
            Ok(version)
        } else {
            Err(DmcError::invalid_params(
                "指定的发布版本与目标游戏版本或加载器不兼容。",
            ))
        };
    }
    versions
        .iter()
        .find(supports)
        .ok_or_else(|| DmcError::not_found("该项目暂无兼容当前版本加载器与游戏版本的发布。"))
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
