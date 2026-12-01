//! 中文本地词典与 Modrinth / CurseForge / BBSMC 多源市场及 MC百科搜索的聚合入口。

mod aggregate;
/// BBSMC 中文市场适配器。
pub mod bbsmc;
/// CurseForge v1 客户端与响应模型。
pub mod curseforge;
/// MC百科在线搜索解析器。
pub mod mcmod_search;
/// Modrinth v2 客户端与响应模型。
pub mod modrinth;
/// 内置词典与本地反查。
pub mod zh_index;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::storage::{AppDb, ZhModSearchHit};
use crate::types::LoaderKind;

use super::mods::{compute_batch_update_plan, BatchUpdatePlan, InstalledModEntry, ModUpdateItem};

/// 多源并行聚合搜索入口。
pub use aggregate::{search_content_aggregated, search_content_aggregated_with_bbsmc};
/// BBSMC 中文市场工具。
pub use bbsmc::*;
/// CurseForge 客户端与分区映射工具。
pub use curseforge::*;
/// MC百科搜索结构与接口。
pub use mcmod_search::*;
/// 市场客户端、项目类型及响应解析。
pub use modrinth::*;
/// 本地词典导入与检索。
pub use zh_index::*;

pub(crate) fn default_source_modrinth() -> String {
    "modrinth".to_owned()
}

pub(crate) fn default_true() -> bool {
    true
}

/// 市场搜索与兼容性过滤条件。
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContentSearchRequest {
    /// 用户输入的关键词。
    pub query: String,
    /// Minecraft 版本过滤条件。
    pub mc_version: Option<String>,
    /// 加载器过滤条件。
    pub loader: Option<LoaderKind>,
    /// 市场项目类型（mod / modpack / shader / resourcepack / datapack）。
    pub project_type: Option<String>,
    /// 来源平台过滤（all / modrinth / curseforge；留空默认为 all）。
    #[serde(default, alias = "provider")]
    pub source: Option<String>,
    /// PCL 风格单选内容分类（如 optimization / technology / worldgen）。
    pub category: Option<String>,
    /// 额外分类或引擎标签（如光影引擎 iris / optifine）。
    pub extra_categories: Vec<String>,
    /// 排序方式（default / relevance / downloads / updated / newest / follows）。
    pub sort: Option<String>,
    /// 分页偏移（从 0 开始）。
    pub offset: usize,
    /// 每页返回多少条项目记录。
    pub limit: usize,
}

impl Default for ContentSearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            mc_version: None,
            loader: None,
            project_type: None,
            source: None,
            category: None,
            extra_categories: Vec::new(),
            sort: None,
            offset: 0,
            limit: 20,
        }
    }
}

/// 一个市场项目及其可选的词典扩展信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContentSearchHit {
    /// 稳定项目 ID（Modrinth 为原始 ID，CurseForge 为 `cf:<数字ID>`）。
    pub project_id: String,
    /// 项目 slug 标识。
    #[serde(default, deserialize_with = "modrinth::nullable_text")]
    pub slug: String,
    /// 展示标题，词典命中后为双语。
    pub title: String,
    /// 项目简介。
    #[serde(default)]
    pub description: String,
    /// 项目类型（mod / modpack / shader / resourcepack / datapack）。
    #[serde(default)]
    pub project_type: String,
    /// 项目下载数。
    #[serde(default)]
    pub downloads: u64,
    /// 项目收藏关注或点赞数。
    #[serde(default)]
    pub follows: u64,
    /// 展示分类与加载器标签。
    #[serde(default)]
    pub display_categories: Vec<String>,
    /// 声明适配的 Minecraft 版本列表。
    #[serde(default)]
    pub versions: Vec<String>,
    /// 最近更新时间（ISO 8601）。
    #[serde(default)]
    pub date_modified: Option<String>,
    /// 项目图标地址。
    #[serde(default)]
    pub icon_url: Option<String>,
    /// 已核对的 MC 百科页面。
    #[serde(default)]
    pub mcmod_url: Option<String>,
    /// 来源平台（`"modrinth"` 或 `"curseforge"`）。
    #[serde(default = "default_source_modrinth")]
    pub source: String,
    /// CurseForge 原始数字项目编号（仅 CurseForge 条目携带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge_id: Option<u64>,
    /// 远端项目详情页链接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
    /// 是否允许第三方启动器直接下载。
    #[serde(default = "default_true")]
    pub allow_distribution: bool,
}

/// 市场搜索结果、本地词典命中、分页总数及远端连接状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContentSearchOutcome {
    /// 去重后的当前页市场项目。
    pub hits: Vec<ContentSearchHit>,
    /// 本地词典候选，未验证远端兼容性。
    pub local_hits: Vec<ZhModSearchHit>,
    /// 所有目标远端市场均因网络错误未完成查询。
    pub offline: bool,
    /// 远端或聚合后的总命中数（包括窗口之外的结果）。
    #[serde(default)]
    pub total_hits: usize,
    /// 分页器可访问的条目上限。双源归并最多 2,000 条，旧缓存可能缺少此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable_total: Option<usize>,
    /// 本次分页偏移。
    #[serde(default)]
    pub offset: usize,
    /// 本次每页条数。
    #[serde(default)]
    pub limit: usize,
    /// 当前是否已配置 CurseForge API Key（仅暴露布尔值，守住 INV-04）。
    #[serde(default)]
    pub curseforge_configured: bool,
    /// CurseForge 未配置或临时降级时的温和提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curseforge_notice: Option<String>,
}

/// 仅查 Modrinth 与本地中文词典（保留原有公开签名兼容调用方）。
pub async fn search_content_with_zh_index(
    db: &AppDb,
    client: &ModrinthClient,
    req: &ContentSearchRequest,
    cancel: CancellationToken,
) -> DmcResult<ContentSearchOutcome> {
    search_content_aggregated(db, client, None, req, cancel).await
}

/// 检查取消状态。
pub(crate) fn check_cancel(cancel: &CancellationToken) -> DmcResult<()> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("Market operation cancelled"));
    }
    Ok(())
}

#[cfg(test)]
mod community_tests;
#[cfg(test)]
mod curseforge_tests;
#[cfg(test)]
mod tests;

/// 校验可公开存储的下载 URL。
pub(crate) fn public_mod_url(input: &str) -> bool {
    url::Url::parse(input).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// 批量识别已安装模组并查询实例兼容更新。
pub async fn plan_batch_mod_updates_zero_ai(
    installed: &[InstalledModEntry],
    loader: LoaderKind,
    mc_version: &str,
    client: &ModrinthClient,
    cancel: CancellationToken,
) -> DmcResult<BatchUpdatePlan> {
    let hashes: Vec<_> = installed.iter().map(|entry| entry.sha512.clone()).collect();
    let current = client
        .lookup_versions_by_hashes(&hashes, cancel.clone())
        .await?;
    let known: Vec<_> = current
        .keys()
        .filter(|hash| hashes.contains(hash))
        .cloned()
        .collect();
    let mut latest = client
        .lookup_latest_updates(&known, &[loader], &[mc_version.into()], cancel)
        .await?;
    latest.retain(|_, version| version.supports(loader, mc_version));
    Ok(compute_batch_update_plan(installed, &current, &latest))
}

/// 解析版本发布时间。
pub(crate) fn published(
    version: &ModrinthVersion,
) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(&version.date_published).ok()
}

/// 提取旧文件的公开下载来源。
pub(crate) fn old_remote(item: &ModUpdateItem) -> Option<String> {
    modrinth::current_file(&item.current, &item.installed.sha512)
        .filter(|f| modrinth::downloadable(f))
        .map(|f| f.url.clone())
}
