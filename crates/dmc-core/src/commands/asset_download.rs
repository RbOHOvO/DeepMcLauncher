//! 非 Mod 玩家资源（资源包 / 光影包 / 数据包 / 整合包）的远端下载解析器，覆盖 Modrinth、CurseForge 与 BBSMC。

use crate::commands::Invocation;
use crate::content::search::modrinth::{ModrinthFile, ModrinthVersion};
use crate::{DmcError, DmcResult};

use super::mod_download::{
    build_resolved_from_file, fetch_cf_versions_with_file_fallback, is_curseforge_source,
    resolve_curseforge_file, DownloadResolution,
};

/// 解析 Modrinth / CurseForge / BBSMC 的非 Mod 资源或整合包下载地址。
pub(super) async fn resolve_non_mod_download(
    ctx: &Invocation<'_>,
    proj_raw: &str,
    source: Option<&str>,
    version_id: Option<&str>,
    mc_version: Option<&str>,
    content_kind: &str,
    valid_name: impl Fn(&str) -> bool,
) -> DmcResult<DownloadResolution> {
    let proj = proj_raw.trim();
    if proj.is_empty() {
        return Err(DmcError::invalid_params("project_id_or_slug 不能为空。"));
    }
    let vid = version_id.map(str::trim).filter(|s| !s.is_empty());
    let games: Vec<String> = mc_version.map(|g| vec![g.to_owned()]).unwrap_or_default();

    if super::bbsmc_ops::is_bbsmc_source(source, proj) {
        return super::bbsmc_ops::resolve_bbsmc_asset_download(
            ctx,
            proj,
            vid,
            mc_version,
            content_kind,
            valid_name,
        )
        .await;
    }
    if is_curseforge_source(source, proj) {
        let mod_id = ctx
            .core()
            .resolve_curseforge_mod_id_cached(proj, ctx.cancel.clone())
            .await?;
        let game_filter = if vid.is_some() { &[][..] } else { &games[..] };
        let versions =
            fetch_cf_versions_with_file_fallback(ctx, mod_id, &[], game_filter, vid).await?;
        let selected = pick_release(&versions, vid, mc_version)?;
        return resolve_curseforge_file(mod_id, selected, content_kind, valid_name);
    }

    let game_filter = if vid.is_some() { &[][..] } else { &games[..] };
    let versions = ctx
        .core()
        .list_modrinth_versions_cached(proj, &[], game_filter, ctx.cancel.clone())
        .await?;
    let selected = pick_release(&versions, vid, mc_version)?;
    let file = pick_modrinth_asset_file(selected, valid_name)?;
    build_resolved_from_file(file).map(DownloadResolution::Download)
}

/// 从发布列表中选择指定 `version_id` 或最匹配 `mc_version` 的版本，显式版本仍须核验游戏版本兼容性。
pub(super) fn pick_release<'a>(
    versions: &'a [ModrinthVersion],
    version_id: Option<&str>,
    mc_version: Option<&str>,
) -> DmcResult<&'a ModrinthVersion> {
    if let Some(id) = version_id {
        let hit = versions
            .iter()
            .find(|v| v.id == id)
            .ok_or_else(|| DmcError::not_found("未找到指定的远端发布版本。"))?;
        if let Some(mc) = mc_version {
            if !hit.game_versions.is_empty() && !hit.game_versions.iter().any(|g| g == mc) {
                return Err(DmcError::invalid_params(format!(
                    "指定的发布版本不支持目标 Minecraft 版本 {mc}。"
                )));
            }
        }
        return Ok(hit);
    }
    if let Some(mc) = mc_version {
        if let Some(hit) = versions
            .iter()
            .find(|v| v.game_versions.iter().any(|g| g == mc))
        {
            return Ok(hit);
        }
    }
    versions
        .first()
        .ok_or_else(|| DmcError::not_found("该项目暂无可用发布文件。"))
}

fn pick_modrinth_asset_file(
    version: &ModrinthVersion,
    valid_name: impl Fn(&str) -> bool,
) -> DmcResult<&ModrinthFile> {
    let eligible = |file: &&ModrinthFile| {
        valid_name(&file.filename)
            && url::Url::parse(&file.url).is_ok_and(|u| {
                u.scheme() == "https"
                    && u.host_str() == Some("cdn.modrinth.com")
                    && u.port().is_none()
                    && u.username().is_empty()
                    && u.password().is_none()
            })
    };
    version
        .files
        .iter()
        .filter(eligible)
        .find(|f| f.primary)
        .or_else(|| version.files.iter().find(eligible))
        .ok_or_else(|| DmcError::invalid_params("该发布版本缺少可安全下载的有效归档文件。"))
}
