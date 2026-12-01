//! CurseForge 整合包远端文件清单解析辅助（从 `manifest.json` 批量换取下载链接与目录归属）。

use std::path::Path;

use serde_json::Value;

use crate::error::{DmcError, DmcResult};
use crate::mc::modpack::ModpackRemoteFile;
use crate::storage::open_regular_file_nofollow;

/// 读取 CurseForge 整合包 `manifest.json` 中的文件 ID 并批量解析下载直链与目标子目录。
pub(super) async fn resolve_curseforge_pack_files(
    client: &crate::content::search::CurseForgeClient,
    archive_path: &Path,
    root_prefix: &str,
    cancel: tokio_util::sync::CancellationToken,
) -> DmcResult<(Vec<ModpackRemoteFile>, usize)> {
    let path = archive_path.to_owned();
    let entry_name = format!("{root_prefix}manifest.json");
    let file_ids: Vec<u64> = tokio::task::spawn_blocking(move || -> DmcResult<Vec<u64>> {
        use std::io::Read;
        let (file, _) = open_regular_file_nofollow(&path)?;
        let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
            .map_err(|_| DmcError::invalid_params("无法重新打开 CurseForge 整合包归档。"))?;
        let entry = zip
            .by_name(&entry_name)
            .map_err(|_| DmcError::invalid_params("缺少 CurseForge manifest.json。"))?;
        let mut raw = Vec::new();
        entry.take(4 * 1024 * 1024).read_to_end(&mut raw)?;
        let doc: Value = serde_json::from_slice(&raw)
            .map_err(|_| DmcError::invalid_params("CurseForge manifest.json 解析失败。"))?;
        let ids = doc["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|item| item["required"].as_bool().unwrap_or(true))
                    .filter_map(|item| item["fileID"].as_u64())
                    .collect()
            })
            .unwrap_or_default();
        Ok(ids)
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取 CurseForge 整合包清单异常：{err}")))??;

    if file_ids.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let resolved = client.get_files_by_ids(&file_ids, cancel.clone()).await?;
    let zip_mod_ids: Vec<u64> = resolved
        .iter()
        .filter(|f| f.file_name.to_ascii_lowercase().ends_with(".zip"))
        .map(|f| f.mod_id)
        .collect();
    let mut zip_subdirs = std::collections::HashMap::new();
    if !zip_mod_ids.is_empty() {
        if let Ok(mods) = client.get_mods_by_ids(&zip_mod_ids, cancel).await {
            for m in mods {
                if let Some(cf_id) = m.curseforge_id {
                    let subdir = match m.project_type.as_str() {
                        "shader" => "shaderpacks",
                        "datapack" => "datapacks",
                        _ => "resourcepacks",
                    };
                    zip_subdirs.insert(cf_id, subdir);
                }
            }
        }
    }

    let mut out = Vec::new();
    for item in resolved {
        let Some(url) = item.download_url else {
            continue;
        };
        let lower = item.file_name.to_ascii_lowercase();
        let subdir = if lower.ends_with(".jar") {
            "mods"
        } else if lower.ends_with(".zip") {
            zip_subdirs
                .get(&item.mod_id)
                .copied()
                .unwrap_or("resourcepacks")
        } else {
            continue;
        };
        let Ok(rel_path) =
            crate::mc::modpack::validate_pack_rel_path(&format!("{subdir}/{}", item.file_name))
        else {
            continue;
        };
        out.push(ModpackRemoteFile {
            rel_path,
            urls: vec![url],
            file_size: (item.file_length > 0).then_some(item.file_length),
            sha1: item.sha1,
            sha512: None,
        });
    }
    let skipped = file_ids.len().saturating_sub(out.len());
    Ok((out, skipped))
}
