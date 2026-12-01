//! Resolve trusted targets, bind optional run evidence and assemble an offline preflight report.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

use super::{m2_cached::compute_mods_fingerprint, m2_content::m2_blocking, AppCore};
use crate::content::{
    checked_path,
    preflight::{
        self, PreflightHost, PreflightInput, PreflightReport, PreflightRequest, PreflightTarget,
        Rosetta,
    },
};
use crate::java::{
    detect_rosetta_status, platform::cached_total_memory_mb, HostPlatform, RosettaStatus,
};
use crate::mc::{
    clones::{clone_root_and_meta, validate_clone_id},
    loaders::patch_cache,
    SharedPool, VersionJson,
};
use crate::storage::{dir_handle::BoundDir, validate_id};
use crate::{ActiveRunRecord, DmcError, DmcResult, ErrorCode, InstanceConfig, LoaderKind};

struct Target {
    root: PathBuf,
    config: InstanceConfig,
    descriptor: PreflightTarget,
    run: Option<ActiveRunRecord>,
}

impl AppCore {
    /// Inspect exactly one formal instance or isolated clone without launching Java or downloading metadata.
    pub async fn preflight(
        &self,
        request: PreflightRequest,
        cancel: CancellationToken,
    ) -> DmcResult<PreflightReport> {
        preflight::check_cancel(&cancel)?;
        let core = self.clone();
        let (target, version, host, pool) = m2_blocking(move || {
            let target = core.preflight_target(&request)?;
            let data = &core.paths()?.data_root;
            let pool = SharedPool::from_data_root(data);
            let version = cached_version(data, &pool, &target.config.game.mc_version)?;
            let host = request
                .host_override
                .unwrap_or_else(|| core.preflight_host());
            Ok((target, version, host, pool))
        })
        .await?;
        preflight::check_cancel(&cancel)?;
        let game = &target.config.game;
        let patch = if game.loader == LoaderKind::Vanilla || game.loader_version.is_empty() {
            None
        } else {
            patch_cache::read(&pool, &game.mc_version, game.loader, &game.loader_version).await?
        };
        let global_memory = self.config.read().await.default_memory_mb;
        let core = self.clone();
        m2_blocking(move || {
            let mods = checked_path(&target.root, "mods")?;
            let before = compute_mods_fingerprint(&target.descriptor.config_fingerprint, &mods);
            let clone_id = target.descriptor.clone_id.clone();
            let id = target.descriptor.instance_id.clone();
            let mut report = preflight::inspect(
                PreflightInput {
                    root: &target.root,
                    target: target.descriptor,
                    config: &target.config,
                    version: version.as_ref(),
                    patch: patch.as_ref(),
                    host: &host,
                    global_memory,
                    run: target.run.as_ref(),
                    redactor: &core.redactor,
                },
                &cancel,
            )?;
            let latest = core
                .persistent()?
                .instance_store
                .config_fingerprint(&id, clone_id.as_deref());
            if !latest.is_ok_and(|fp| compute_mods_fingerprint(&fp, &mods) == before) {
                report.coverage.partial = true;
                report.coverage.skipped_checks.push("target_changed".into());
            }
            Ok(report)
        })
        .await
    }

    fn preflight_target(&self, request: &PreflightRequest) -> DmcResult<Target> {
        let formal = request.instance_id.as_deref();
        let clone = request.clone_id.as_deref();
        match (formal, clone) {
            (Some(id), None) => validate_id(id)?,
            (None, Some(id)) => validate_clone_id(id)?,
            _ => {
                return Err(DmcError::invalid_params(
                    "Specify exactly one of instance_id and clone_id",
                ))
            }
        }
        let run = request
            .run_id
            .as_deref()
            .map(|id| {
                validate_id(id)?;
                let run = self
                    .db()?
                    .get_run(id)?
                    .ok_or_else(|| DmcError::not_found("Unknown preflight run"))?;
                if run.clone_id.as_deref() != clone
                    || run.is_clone != clone.is_some()
                    || formal.is_some_and(|id| run.instance_id != id)
                {
                    return Err(DmcError::sandbox_violation(
                        "Preflight run belongs to another target",
                    ));
                }
                Ok(run)
            })
            .transpose()?;
        let (root, config, fingerprint) = if let Some(cid) = clone {
            let p = self.persistent()?;
            let data = &p.paths.data_root;
            let (root, meta) = clone_root_and_meta(data, cid)?;
            if run
                .as_ref()
                .is_some_and(|r| r.instance_id != meta.source_instance_id)
            {
                return Err(DmcError::sandbox_violation(
                    "Clone run has another source instance",
                ));
            }
            let (config, fp) = p.instance_store.load_clone_with_fingerprint(cid)?;
            if config.id != meta.source_instance_id {
                return Err(DmcError::sandbox_violation(
                    "Clone configuration source mismatch",
                ));
            }
            (root, config, fp)
        } else {
            let id = formal.expect("exactly one target");
            let root = self.m2_root(id)?;
            let (config, fp) = self.load_instance_with_fingerprint(id)?;
            (root, config, fp)
        };
        let descriptor = PreflightTarget {
            instance_id: config.id.clone(),
            clone_id: clone.map(str::to_string),
            mutation_rev: config.mutation_rev,
            config_fingerprint: fingerprint,
        };
        Ok(Target {
            root,
            descriptor,
            config,
            run,
        })
    }

    fn preflight_host(&self) -> PreflightHost {
        let platform = HostPlatform::current();
        let rosetta = match detect_rosetta_status(platform) {
            RosettaStatus::Installed => Rosetta::Installed,
            RosettaStatus::Missing { .. } => Rosetta::Missing,
            RosettaStatus::NotApplicable => Rosetta::NotApplicable,
        };
        PreflightHost {
            platform,
            physical_mib: cached_total_memory_mb(),
            rosetta,
            probed_runtimes: self
                .meta_cache()
                .get_java(Duration::from_secs(300))
                .unwrap_or_default(),
            inherited_java_options: ["_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS"]
                .iter()
                .any(|key| std::env::var_os(key).is_some_and(|s| !s.is_empty())),
        }
    }
}

fn cached_version(data: &Path, pool: &SharedPool, id: &str) -> DmcResult<Option<VersionJson>> {
    let path = pool.version_json_path(id)?;
    let rel = path
        .strip_prefix(data)
        .map_err(|_| DmcError::sandbox_violation("Invalid version metadata path"))?;
    let result = BoundDir::open_trusted_root(data)?
        .target(rel, false)
        .and_then(|target| target.read_bounded(8 * 1024 * 1024));
    match result {
        Ok(bytes) => Ok(serde_json::from_slice::<VersionJson>(&bytes)
            .ok()
            .filter(|v| v.id == id && v.required_java_major() > 0)),
        Err(err) if matches!(err.code, ErrorCode::NotFound | ErrorCode::InvalidParams) => Ok(None),
        Err(err) => Err(err),
    }
}
