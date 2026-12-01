//! 快照回滚预检模型与远端恢复文件临时下载区。

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::error::{DmcError, DmcResult};
use crate::net::{MirrorRegistry, MultiSourceDownloader, NetClient};
use crate::storage::snapshots_io::metadata;
use crate::storage::workspace::BoundFile;
use crate::storage::{AppDb, SnapshotManifest};
use crate::types::{AssetKind, DownloadItem, HashSpec, NetworkSettings};

pub(in crate::storage) fn public_download_url(input: &str) -> bool {
    url::Url::parse(input).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
    })
}

pub(in crate::storage) fn lookup_mod_source(
    db: Option<&AppDb>,
    sha256: &str,
) -> DmcResult<Option<String>> {
    Ok(match db {
        Some(db) => db
            .get(&format!("mod_source:{sha256}"))?
            .filter(|url| public_download_url(url)),
        None => None,
    })
}

pub(in crate::storage) struct DownloadStage(PathBuf);

impl DownloadStage {
    pub(in crate::storage) async fn download_sources(
        downloader: Option<&MultiSourceDownloader>,
        db: Option<&AppDb>,
        root: &Path,
        manifest: &SnapshotManifest,
        preflight: &RollbackPreflight,
        cancel: CancellationToken,
    ) -> DmcResult<Option<DownloadStage>> {
        if preflight.downloadable_from_remote.is_empty() {
            return Ok(None);
        }
        let downloader = match downloader {
            Some(client) => client.clone(),
            None => MultiSourceDownloader::with_defaults(
                NetClient::new(&NetworkSettings::default(), None)?,
                Arc::new(MirrorRegistry::default()),
                None,
            ),
        };
        let parent = Rc::new(metadata(root)?).child("snapshots")?;
        let name = format!(".rollback_{}", Ulid::new());
        parent.mkdir(&name)?;
        drop(parent);
        let stage = Self(root.join(".dmc/snapshots").join(name));
        let mut jobs = BTreeMap::new();
        for entry in manifest.mods.iter().chain(&manifest.packs) {
            if preflight.downloadable_from_remote.contains(&entry.rel_path) {
                let url = entry
                    .remote_url
                    .as_deref()
                    .filter(|u| public_download_url(u))
                    .map(str::to_owned)
                    .or(lookup_mod_source(db, &entry.sha256)?)
                    .ok_or_else(|| DmcError::invalid_params("Missing recovery URL"))?;
                jobs.entry(&entry.sha256).or_insert(DownloadItem {
                    url,
                    asset_kind: AssetKind::Mod,
                    dest_path: stage.0.join(&entry.sha256),
                    hash: Some(HashSpec::Sha256(entry.sha256.clone())),
                    expected_size: Some(entry.size_bytes),
                    allow_mirrors: false,
                });
            }
        }
        downloader
            .download_batch(
                Ulid::new().to_string(),
                "snapshot rollback",
                jobs.into_values().collect(),
                cancel,
            )
            .await?;
        Ok(Some(stage))
    }

    pub(in crate::storage) fn open_required(stage: Option<&Self>, sha: &str) -> DmcResult<File> {
        let stage = stage.ok_or_else(|| DmcError::rollback_missing_files("Missing staged Mod"))?;
        BoundFile::from_path(&stage.0.join(sha))?
            .open()?
            .map(|(file, _)| file)
            .ok_or_else(|| DmcError::rollback_missing_files("Staged Mod file is missing"))
    }
}

impl Drop for DownloadStage {
    fn drop(&mut self) {
        let _ = crate::storage::paths::remove_dir_all_resilient(&self.0);
    }
}

/// 回滚前核验到的文件恢复来源。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RollbackPreflight {
    /// 待回滚的快照 ID。
    pub snapshot_id: String,
    /// 当前实例、回收区和远端均无法提供的文件。
    pub missing_local_files: Vec<String>,
    /// 可从完整回收副本恢复的文件。
    pub restorable_from_trash: Vec<String>,
    /// 可通过公开地址下载的文件。
    pub downloadable_from_remote: Vec<String>,
    /// 经校验的归档配置文件数。
    pub config_files_count: usize,
}

impl RollbackPreflight {
    pub(in crate::storage) fn require_sources(&self, skip_missing: bool) -> DmcResult<()> {
        if !skip_missing && !self.missing_local_files.is_empty() {
            return Err(DmcError::rollback_missing_files(
                self.missing_local_files.join(", "),
            ));
        }
        Ok(())
    }
}
