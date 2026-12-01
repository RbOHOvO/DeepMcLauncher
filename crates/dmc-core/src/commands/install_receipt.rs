//! 将安装事务或整合包导入的结果编码为市场回执，手动下载分支在任何文件写入前返回。

use serde::Serialize;
use serde_json::{json, Value};

use crate::commands::{handlers_community::validate_browser_open_url, schema::result};
use crate::content::search::ModrinthVersion;
use crate::DmcResult;

/// 保留历史调用方直接读取的 mutation_rev、instance_id 等顶层字段。
pub(super) fn installed(report: impl Serialize) -> DmcResult<Value> {
    #[derive(Serialize)]
    struct Installed<T> {
        installed: bool,
        requires_manual_download: bool,
        #[serde(flatten)]
        report: T,
    }
    result(Installed {
        installed: true,
        requires_manual_download: false,
        report,
    })
}

/// 回执中的链接与 system.open_url 使用同一检查；外部链接无效时回退到已知项目主页。
pub(super) fn manual_download(
    source: &str,
    content_kind: &str,
    project_id: &str,
    version: &ModrinthVersion,
    external_url: Option<&str>,
    project_page: &str,
    hint: &str,
) -> Value {
    let project_page = validate_browser_open_url(project_page).ok();
    let external_url = external_url.and_then(|url| validate_browser_open_url(url).ok());
    let download_page = external_url.as_ref().or(project_page.as_ref());
    json!({
        "installed": false,
        "requires_manual_download": true,
        "source": source,
        "content_kind": content_kind,
        "project_id": project_id,
        "version_id": version.id,
        "version_number": version.version_number,
        "game_versions": version.game_versions,
        "loaders": version.loaders,
        "external_url": download_page,
        "external_download_url": download_page,
        "project_page_url": project_page,
        "hint": hint,
    })
}

#[cfg(test)]
#[path = "install_receipt_tests.rs"]
mod tests;
