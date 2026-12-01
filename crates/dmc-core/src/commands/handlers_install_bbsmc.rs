//! BBSMC 中文市场资源与整合包安装处理器：支持直链 CDN 一键安装、CurseForge 跳转自动经 MCIM 解析安装、
//! 以及网盘/外部页结构化下载指引返回（覆盖整合包、模组、光影包、资源包与数据包）。

use std::path::Path;

use serde_json::Value;
use ulid::Ulid;

use crate::commands::handlers_install::import_instance_authorized;
use crate::commands::schema_gui::{ImportModpackParams, InstallContentParams};
use crate::commands::Invocation;
use crate::content::mods::mod_rel;
use crate::content::search::bbsmc::{
    bbsmc_project_page_url, classify_bbsmc_version, is_prefixed_bbsmc_id, parse_bbsmc_id,
    BbsmcDownloadKind,
};
use crate::content::search::modrinth::ModrinthVersion;
use crate::types::{GameSpec, HashSpec};
use crate::{DmcError, DmcResult};

use super::asset_download::pick_release;
use super::asset_ops::download_single_asset;
use super::mod_download::{select_version, DownloadResolution, ResolvedModDownload};
use super::verify_downloaded_hashes;

/// 判断调用参数是否指向 BBSMC 中文市场来源。
pub(super) fn is_bbsmc_source(source: Option<&str>, id_or_slug: &str) -> bool {
    source
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("bbsmc"))
        || is_prefixed_bbsmc_id(id_or_slug)
}

/// 解析 BBSMC 模组下载：支持直链 `.jar`、CurseForge 跳转与网盘/外部页结构化指引。
pub(super) async fn resolve_bbsmc_mod_download(
    ctx: &Invocation<'_>,
    proj_raw: &str,
    version_id: Option<&str>,
    game: &GameSpec,
) -> DmcResult<DownloadResolution> {
    let clean_id = parse_bbsmc_id(proj_raw)
        .ok_or_else(|| DmcError::invalid_params("BBSMC 项目标识无效。"))?
        .to_owned();
    let (loaders, games): (&[_], &[_]) = if version_id.is_some() {
        (&[], &[])
    } else {
        (
            std::slice::from_ref(&game.loader),
            std::slice::from_ref(&game.mc_version),
        )
    };
    let versions = ctx
        .core()
        .list_bbsmc_versions_cached(&clean_id, loaders, games, ctx.cancel.clone())
        .await?;
    let selected = select_version(&versions, version_id, game)?;
    resolve_bbsmc_version(ctx, &clean_id, "mod", selected, |name| {
        name.to_ascii_lowercase().ends_with(".jar") && mod_rel(name).is_ok()
    })
    .await
}

/// 解析 BBSMC 资源包/光影包/数据包下载：支持直链 `.zip`、CurseForge 跳转与网盘/外部页结构化指引。
pub(super) async fn resolve_bbsmc_asset_download(
    ctx: &Invocation<'_>,
    proj_raw: &str,
    version_id: Option<&str>,
    mc_version: Option<&str>,
    content_kind: &str,
    valid_name: impl Fn(&str) -> bool,
) -> DmcResult<DownloadResolution> {
    let clean_id = parse_bbsmc_id(proj_raw)
        .ok_or_else(|| DmcError::invalid_params("BBSMC 项目标识无效。"))?
        .to_owned();
    let games: Vec<String> = if version_id.is_some() {
        Vec::new()
    } else {
        mc_version.map(|g| vec![g.to_owned()]).unwrap_or_default()
    };
    let versions = ctx
        .core()
        .list_bbsmc_versions_cached(&clean_id, &[], &games, ctx.cancel.clone())
        .await?;
    let selected = pick_release(&versions, version_id, mc_version)?;
    resolve_bbsmc_version(ctx, &clean_id, content_kind, selected, valid_name).await
}

/// 安装 BBSMC 整合包：
/// - 直链 CDN（如 `cdn.bbsmc.net`）→ 自动下载校验并建版补核心；
/// - CurseForge 跳转链接 → 经 CurseForge / MCIM 解析真实文件直链并一键建版；
/// - 夸克/百度等网盘链接 → 返回结构化 `requires_manual_download: true` 与精确指引。
pub(super) async fn install_bbsmc_modpack(
    ctx: Invocation<'_>,
    p: InstallContentParams,
) -> DmcResult<Value> {
    let clean_id = parse_bbsmc_id(&p.project_id_or_slug)
        .ok_or_else(|| DmcError::invalid_params("BBSMC 项目标识无效。"))?
        .to_owned();
    let vid = p
        .version_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let versions = ctx
        .core()
        .list_bbsmc_versions_cached(&clean_id, &[], &[], ctx.cancel.clone())
        .await?;
    let selected = pick_release(&versions, vid, None)?;

    match resolve_bbsmc_version(&ctx, &clean_id, "modpack", selected, is_valid_pack_name).await? {
        DownloadResolution::Download(spec) => download_and_import_pack(ctx, &p, &spec).await,
        DownloadResolution::ManualDownload(payload) => Ok(payload),
    }
}

pub(super) async fn resolve_bbsmc_version(
    ctx: &Invocation<'_>,
    clean_id: &str,
    content_kind: &str,
    selected: &ModrinthVersion,
    valid_name: impl Fn(&str) -> bool,
) -> DmcResult<DownloadResolution> {
    let page_url = bbsmc_project_page_url(content_kind, clean_id);
    match classify_bbsmc_version(selected, &valid_name) {
        Some(BbsmcDownloadKind::DirectArchive { file, file_name }) => Ok(
            DownloadResolution::Download(build_bbsmc_resolved(file, file_name)),
        ),
        Some(BbsmcDownloadKind::CurseForgeRedirect {
            file_id, web_url, ..
        }) => {
            if let Some(cf) = ctx.core().curseforge_client()? {
                if let Ok(files) = cf.get_files_by_ids(&[file_id], ctx.cancel.clone()).await {
                    if let Some(resolved) = files.into_iter().find(|f| f.file_id == file_id) {
                        if let Some(url) = resolved.download_url {
                            if valid_name(&resolved.file_name) {
                                return Ok(DownloadResolution::Download(ResolvedModDownload {
                                    url,
                                    file_name: resolved.file_name,
                                    primary_hash: resolved.sha1.clone().map(HashSpec::Sha1),
                                    sha256: None,
                                    sha1: resolved.sha1,
                                    sha512: None,
                                    expected_size: (resolved.file_length > 0)
                                        .then_some(resolved.file_length),
                                    allow_missing_hash: true,
                                }));
                            }
                        }
                    }
                }
            }
            Ok(DownloadResolution::ManualDownload(manual_download_payload(
                clean_id,
                content_kind,
                selected,
                &web_url,
                &page_url,
            )))
        }
        Some(BbsmcDownloadKind::ExternalPage { url }) => Ok(DownloadResolution::ManualDownload(
            manual_download_payload(clean_id, content_kind, selected, &url, &page_url),
        )),
        None => Ok(DownloadResolution::ManualDownload(manual_download_payload(
            clean_id,
            content_kind,
            selected,
            &page_url,
            &page_url,
        ))),
    }
}

fn is_valid_pack_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
        && (lower.ends_with(".mrpack") || lower.ends_with(".zip"))
}

fn build_bbsmc_resolved(
    file: &crate::content::search::modrinth::ModrinthFile,
    file_name: String,
) -> ResolvedModDownload {
    let pick_hex = |algo: &str, len: usize| {
        file.hashes
            .get(algo)
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == len && h.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let sha256 = pick_hex("sha256", 64);
    let sha1 = pick_hex("sha1", 40);
    let sha512 = pick_hex("sha512", 128);
    let primary_hash = sha256
        .clone()
        .map(HashSpec::Sha256)
        .or_else(|| sha1.clone().map(HashSpec::Sha1));
    ResolvedModDownload {
        url: file.url.clone(),
        file_name,
        primary_hash,
        sha256,
        sha1,
        sha512,
        expected_size: (file.size > 0).then_some(file.size),
        allow_missing_hash: true,
    }
}

async fn download_and_import_pack(
    ctx: Invocation<'_>,
    p: &InstallContentParams,
    spec: &ResolvedModDownload,
) -> DmcResult<Value> {
    let data_root = ctx.core().paths()?.data_root.clone();
    let ext = if spec.file_name.to_ascii_lowercase().ends_with(".mrpack") {
        "mrpack"
    } else {
        "zip"
    };
    let tmp_dir = data_root.join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_pack = tmp_dir.join(format!("bbsmc_pack_{}.{ext}", Ulid::new()));
    download_single_asset(&ctx, None, spec, &tmp_pack).await?;

    if spec.sha256.is_some() || spec.sha1.is_some() || spec.sha512.is_some() {
        let tmp_check = tmp_pack.clone();
        let (e256, e1, e512) = (spec.sha256.clone(), spec.sha1.clone(), spec.sha512.clone());
        let verified = tokio::task::spawn_blocking(move || {
            verify_downloaded_hashes(&tmp_check, e256.as_deref(), e1.as_deref(), e512.as_deref())
        })
        .await
        .map_err(|err| DmcError::internal(format!("整合包哈希校验任务异常：{err}")))?;
        if let Err(err) = verified {
            let _ = tokio::fs::remove_file(&tmp_pack).await;
            return Err(err);
        }
    }

    let imported = import_pack_and_cleanup(ctx, &tmp_pack, p.name.clone(), p.install_core).await;
    super::receipt::installed(imported?)
}

async fn import_pack_and_cleanup(
    ctx: Invocation<'_>,
    tmp_pack: &Path,
    name: Option<String>,
    install_core: bool,
) -> DmcResult<crate::mc::modpack::ModpackImportReport> {
    let res = import_instance_authorized(
        ctx,
        ImportModpackParams {
            archive_path: tmp_pack.to_path_buf(),
            name,
            install_core,
        },
    )
    .await;
    let _ = tokio::fs::remove_file(tmp_pack).await;
    res
}

fn manual_download_payload(
    clean_id: &str,
    content_kind: &str,
    version: &ModrinthVersion,
    external_url: &str,
    project_page_url: &str,
) -> Value {
    let hint = if content_kind == "modpack" {
        "该整合包由作者托管在网盘或外部页面，无法直链自动下载。请先调用 instance.scan_downloads 检查 ~/Downloads 是否已有该整合包；若尚未下载，请调用 system.open_url 为玩家打开 external_download_url，待玩家下载完成后再扫描并用 instance.import 导入。"
    } else {
        "该资源由作者托管在网盘或外部页面，无法直链自动下载。请调用 system.open_url 为玩家打开 external_download_url，待玩家下载完成后再使用 content.import_local 导入对应目录。"
    };
    super::receipt::manual_download(
        "bbsmc",
        content_kind,
        &format!("bbsmc:{clean_id}"),
        version,
        Some(external_url),
        project_page_url,
        hint,
    )
}
