//! 查询市场项目详情，并按加载器与游戏版本筛选发布版本。

use serde_json::Value;

use crate::commands::schema::result;
use crate::commands::schema_gui::{GetProjectParams, ListProjectVersionsParams};
use crate::commands::{check_cancel, Invocation};
use crate::{DmcError, DmcResult};

use super::bbsmc_ops;
use super::mod_download::is_curseforge_source;

/// 查询 Modrinth、CurseForge 或 BBSMC 项目详情并关联本地中文词典译名与 MC 百科链接（自动命中二级缓存）。
pub(in crate::commands) async fn get_project(
    ctx: Invocation<'_>,
    p: GetProjectParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let slug_or_id = p.id_or_slug.trim();
    if slug_or_id.is_empty() {
        return Err(DmcError::invalid_params("id_or_slug 不能为空。"));
    }
    if bbsmc_ops::is_bbsmc_source(p.source.as_deref(), slug_or_id) {
        return ctx
            .core()
            .get_bbsmc_project_cached(slug_or_id, ctx.cancel.clone())
            .await;
    }
    if is_curseforge_source(p.source.as_deref(), slug_or_id) {
        let mod_id = ctx
            .core()
            .resolve_curseforge_mod_id_cached(slug_or_id, ctx.cancel.clone())
            .await?;
        return ctx
            .core()
            .get_curseforge_project_cached(mod_id, ctx.cancel.clone())
            .await;
    }
    ctx.core()
        .get_modrinth_project_cached(slug_or_id, ctx.cancel.clone())
        .await
}

/// 按可选加载器与游戏版本过滤列出 Modrinth、CurseForge 或 BBSMC 项目可用发布版本（自动命中二级缓存与单飞合并）。
pub(in crate::commands) async fn list_project_versions(
    ctx: Invocation<'_>,
    p: ListProjectVersionsParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let slug_or_id = p.id_or_slug.trim();
    if slug_or_id.is_empty() {
        return Err(DmcError::invalid_params("id_or_slug 不能为空。"));
    }
    let versions = if bbsmc_ops::is_bbsmc_source(p.source.as_deref(), slug_or_id) {
        ctx.core()
            .list_bbsmc_versions_cached(
                slug_or_id,
                &p.loaders,
                &p.game_versions,
                ctx.cancel.clone(),
            )
            .await?
    } else if is_curseforge_source(p.source.as_deref(), slug_or_id) {
        let mod_id = ctx
            .core()
            .resolve_curseforge_mod_id_cached(slug_or_id, ctx.cancel.clone())
            .await?;
        ctx.core()
            .list_curseforge_versions_cached(
                mod_id,
                &p.loaders,
                &p.game_versions,
                ctx.cancel.clone(),
            )
            .await?
    } else {
        ctx.core()
            .list_modrinth_versions_cached(
                slug_or_id,
                &p.loaders,
                &p.game_versions,
                ctx.cancel.clone(),
            )
            .await?
    };
    result(versions)
}
