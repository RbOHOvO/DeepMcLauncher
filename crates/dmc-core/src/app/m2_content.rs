//! 应用层模组市场、文件维护、体检与脱敏崩报入口。

use std::fs::File;
use std::io;
use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

#[path = "m2_crash.rs"]
mod crash_ops;
mod mod_changes;

use super::m2_cached::compute_mods_fingerprint;
use super::AppCore;
use crate::content::checked_path;
use crate::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use crate::content::mod_icons::{resolve_missing_mod_icons, ResolveModIconsResult};
use crate::content::mods::InstalledModEntry;
use crate::content::search::{
    search_zh_local, seed_builtin_zh_index, ContentSearchOutcome, ContentSearchRequest,
    ModrinthClient,
};
use crate::error::{DmcError, DmcResult};
use crate::mc::{SharedPool, VersionJson};
use crate::storage::dir_handle::BoundDir;
use crate::storage::{validate_id, ZhModSearchHit};

impl AppCore {
    /// 若词典为空则导入内置译名，返回本次导入条数。
    pub fn ensure_zh_mod_index_seeded(&self) -> DmcResult<usize> {
        if self.meta_cache().is_zh_seeded() {
            return Ok(0);
        }
        let inserted = seed_builtin_zh_index(self.db()?)?;
        self.meta_cache().mark_zh_seeded();
        Ok(inserted)
    }

    /// 查找本地中文与别名词条。
    pub fn search_zh_mods_local(
        &self,
        query: &str,
        limit: usize,
    ) -> DmcResult<Vec<ZhModSearchHit>> {
        self.ensure_zh_mod_index_seeded()?;
        search_zh_local(self.db()?, query, limit)
    }

    /// 用当前全局网络配置构造市场客户端，支持代理热更新。
    pub fn modrinth_client(&self) -> ModrinthClient {
        ModrinthClient::new(self.net_client.current_http())
    }

    /// 查询 Modrinth 市场，以本地词典提供中文反查、二级缓存复用和断网结果。
    pub async fn search_content(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ContentSearchOutcome> {
        self.search_content_cached(req, cancel).await
    }

    /// 读取正式实例配置，先比对 `instance.toml` + `mods/` 磁盘指纹命中热缓存，未变动时 0ms 返回；有改动时在阻塞池执行三层套娃体检。
    pub async fn inspect_instance_mods(&self, instance_id: &str) -> DmcResult<InspectionReport> {
        let id_owned = instance_id.to_owned();
        self.with_inspection(instance_id, move |core, request, toml_fp| {
            let fp = compute_mods_fingerprint(&toml_fp, &request.mods_dir);
            if let Some(hit) = core.meta_cache().get_inspection(&id_owned, &fp) {
                return Ok(hit);
            }
            let report = inspect_instance(&request)?;
            core.meta_cache()
                .put_inspection(&id_owned, fp, report.clone());
            Ok(report)
        })
        .await
    }

    /// 安全读取指定运行的日志尾段，按行再次脱敏后返回。
    pub async fn read_run_log(
        &self,
        instance_id: &str,
        run_id: &str,
        tail_lines: usize,
    ) -> DmcResult<Vec<String>> {
        validate_id(run_id)?;
        let (core, id) = (self.clone(), instance_id.to_owned());
        let relative = format!(".dmc/game_logs/{run_id}.log");
        m2_blocking(move || {
            let root = core.m2_root(&id)?;
            let path = checked_path(&root, &relative)?;
            let (file, _) = crate::storage::metadata_dir::open_regular_nofollow(&path)?;
            crash_ops::read_redacted_tail(file, tail_lines, &core.redactor)
        })
        .await
    }

    /// 列出实例的已启用和已禁用模组、文件指纹、展示名与内嵌图标（命中目录指纹缓存时 0ms，自动关联中文词典与已缓存远端图标）。
    pub async fn list_instance_mods(&self, instance_id: &str) -> DmcResult<Vec<InstalledModEntry>> {
        Ok(self.list_instance_mods_with_root(instance_id).await?.1)
    }

    /// 联网补全当前实例中缺少内嵌图标的模组远端图标，并持久化至 `cache_kv`。
    pub async fn resolve_instance_mod_icons(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<ResolveModIconsResult> {
        let (root, mods) = self.list_instance_mods_with_root(instance_id).await?;
        let db = self.db_opt().cloned();
        let cf = self.curseforge_client().ok().flatten();
        resolve_missing_mod_icons(root, mods, db, self.modrinth_client(), cf, cancel).await
    }

    /// 在阻塞池异步校验并返回正式实例的规范路径，避免阻塞 Tokio 工作线程。
    pub(super) async fn m2_root_async(&self, id: &str) -> DmcResult<PathBuf> {
        let (core, id) = (self.clone(), id.to_owned());
        m2_blocking(move || core.m2_root(&id)).await
    }

    /// 校验正式实例的规范路径与目录边界。
    pub(super) fn m2_root(&self, id: &str) -> DmcResult<PathBuf> {
        Ok(self.m2_bound_root(id)?.path().to_owned())
    }

    /// Open the formal instance relative to the configured DataRoot without following aliases.
    pub(super) fn m2_bound_root(&self, id: &str) -> DmcResult<BoundDir> {
        validate_id(id)?;
        BoundDir::open_trusted_root(&self.paths()?.data_root)?
            .child("instances", false)?
            .child(id, false)
    }

    async fn with_inspection<T: Send + 'static>(
        &self,
        id: &str,
        run: impl FnOnce(&AppCore, InspectInstanceRequest, String) -> DmcResult<T> + Send + 'static,
    ) -> DmcResult<T> {
        let core = self.clone();
        let id = id.to_owned();
        m2_blocking(move || {
            let (request, fingerprint) = core.inspection_request(&id)?;
            run(&core, request, fingerprint)
        })
        .await
    }

    fn inspection_request(&self, id: &str) -> DmcResult<(InspectInstanceRequest, String)> {
        let (config, fingerprint) = self.load_instance_with_fingerprint(id)?;
        let root = self.m2_root(id)?;
        let pool = SharedPool::from_data_root(&self.paths()?.data_root);
        validate_id(&config.game.mc_version)?;
        let path = pool.version_json_path(&config.game.mc_version)?;
        let java_major = match File::open(path) {
            Ok(file) => serde_json::from_reader::<_, VersionJson>(io::BufReader::new(file))?
                .required_java_major(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                infer_default_java_major(&config.game.mc_version)
            }
            Err(err) => return Err(err.into()),
        };
        Ok((
            InspectInstanceRequest {
                mods_dir: checked_path(&root, "mods")?,
                mc_version: config.game.mc_version,
                java_major,
                loader: config.game.loader,
                loader_version: config.game.loader_version,
                budget: Default::default(),
            },
            fingerprint,
        ))
    }
}

fn infer_default_java_major(mc: &str) -> u32 {
    match crate::java::parse_mc_version_tuple(mc) {
        Some((maj, min, _)) if (maj, min) >= (26, 1) => 25,
        Some((1, min, patch)) if (min, patch) >= (20, 5) => 21,
        Some((1, min, _)) if min >= 18 => 17,
        Some((1, 17, _)) => 16,
        _ => 8,
    }
}

/// 在线程池中执行体检与本地文件处理。
pub(super) async fn m2_blocking<T: Send + 'static>(
    run: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|err| DmcError::internal(format!("Content task failed: {err}")))?
}
