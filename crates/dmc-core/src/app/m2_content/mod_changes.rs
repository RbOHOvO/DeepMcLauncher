//! 在实例写锁内维护模组，规划并复核缺失前置与批量更新后再提交。

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use crate::content::mods::{
    apply_batch_mod_updates_zero_ai_with_call_id, apply_missing_deps_zero_ai_with_call_id,
    plan_batch_mod_updates_zero_ai, plan_missing_deps_zero_ai, remove_mod_to_trash,
    toggle_mod_file, BatchUpdatePlan, MissingDepResolutionPlan, ModApplyTarget, ModMutationResult,
};
use crate::{DmcError, DmcResult};

use super::{m2_blocking, AppCore};

impl AppCore {
    /// 在实例写锁内切换一个模组的启用状态。
    pub async fn toggle_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        enable: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        let res = self
            .with_m2_write(instance_id, move |c| {
                toggle_mod_file(c.root, c.id, &name, enable, c.snapshots, c.trash, c.db)
            })
            .await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 在实例写锁内移除模组并把旧包保留在回收区。
    pub async fn remove_instance_mod(
        &self,
        instance_id: &str,
        file_name: &str,
        has_remote_source: bool,
    ) -> DmcResult<ModMutationResult> {
        let name = file_name.to_owned();
        let res = self
            .with_m2_write(instance_id, move |c| {
                let s = has_remote_source;
                remove_mod_to_trash(c.root, c.id, &name, s, c.snapshots, c.trash, c.db)
            })
            .await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 体检实例，规划有唯一远端匹配的缺失前置。
    pub async fn plan_instance_missing_deps(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        let (request, report) = self
            .with_inspection(instance_id, |_, request, _| {
                let report = inspect_instance(&request)?;
                Ok((request, report))
            })
            .await?;
        self.plan_missing(&request, &report, cancel).await
    }

    /// 复核并安装缺失前置。
    pub async fn apply_instance_missing_deps(
        &self,
        instance_id: &str,
        plan: MissingDepResolutionPlan,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        self.apply_instance_missing_deps_with_call_id(instance_id, plan, None, cancel)
            .await
    }

    /// 复核并安装缺失前置，同时透传可选命令 `call_id` 供任务中心精确取消。
    pub async fn apply_instance_missing_deps_with_call_id(
        &self,
        instance_id: &str,
        plan: MissingDepResolutionPlan,
        call_id: Option<String>,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        let target = self.mod_apply_target(instance_id).await?;
        if !plan.ready_to_install.is_empty() {
            let req = target.inspection.clone();
            let report = m2_blocking(move || inspect_instance(&req)).await?;
            let fresh = self
                .plan_missing(&target.inspection, &report, cancel.clone())
                .await?;
            if !plan
                .ready_to_install
                .iter()
                .all(|i| fresh.ready_to_install.contains(i))
            {
                return Err(DmcError::instance_busy("Missing dependency plan changed"));
            }
        }
        let res = apply_missing_deps_zero_ai_with_call_id(target, plan, call_id, cancel).await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    /// 按实例环境及已安装模组指纹规划批量更新。
    pub async fn plan_instance_mod_updates(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> DmcResult<BatchUpdatePlan> {
        let (core, id) = (self.clone(), instance_id.to_owned());
        let (game, installed) = m2_blocking(move || {
            let (config, fingerprint) = core.load_instance_with_fingerprint(&id)?;
            let _ = core.ensure_zh_mod_index_seeded();
            let mods = core.list_mods_at(&core.m2_root(&id)?, &fingerprint)?;
            Ok((config.game, mods))
        })
        .await?;
        plan_batch_mod_updates_zero_ai(
            &installed,
            game.loader,
            &game.mc_version,
            &self.modrinth_client(),
            cancel,
        )
        .await
    }

    /// 重新核实远端来源与兼容性，在单次事务中应用所选更新。
    pub async fn apply_instance_mod_updates(
        &self,
        instance_id: &str,
        plan: BatchUpdatePlan,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        self.apply_instance_mod_updates_with_call_id(instance_id, plan, None, cancel)
            .await
    }

    /// 重新核实远端来源与兼容性并应用所选更新，透传可选命令 `call_id` 供任务中心精确取消。
    pub async fn apply_instance_mod_updates_with_call_id(
        &self,
        instance_id: &str,
        plan: BatchUpdatePlan,
        call_id: Option<String>,
        cancel: CancellationToken,
    ) -> DmcResult<ModMutationResult> {
        let target = self.mod_apply_target(instance_id).await?;
        if !plan.updatable.is_empty() {
            let selected: Vec<_> = plan.updatable.iter().map(|i| i.installed.clone()).collect();
            let fresh = plan_batch_mod_updates_zero_ai(
                &selected,
                target.inspection.loader,
                &target.inspection.mc_version,
                &self.modrinth_client(),
                cancel.clone(),
            )
            .await?;
            if !plan.updatable.iter().all(|i| fresh.updatable.contains(i)) {
                return Err(DmcError::instance_busy("Mod update plan changed"));
            }
        }
        let res = apply_batch_mod_updates_zero_ai_with_call_id(target, plan, call_id, cancel).await;
        self.meta_cache().invalidate_inspection(instance_id);
        res
    }

    async fn plan_missing(
        &self,
        request: &InspectInstanceRequest,
        report: &InspectionReport,
        cancel: CancellationToken,
    ) -> DmcResult<MissingDepResolutionPlan> {
        plan_missing_deps_zero_ai(
            report,
            request.loader,
            &request.mc_version,
            &self.modrinth_client(),
            cancel,
        )
        .await
    }

    async fn mod_apply_target(&self, id: &str) -> DmcResult<ModApplyTarget> {
        let instance_id = id.to_owned();
        self.with_inspection(id, move |core, inspection, toml_sha256| {
            Ok(ModApplyTarget {
                root: core.m2_root(&instance_id)?,
                instance_id,
                toml_sha256,
                inspection,
                locks: core.instance_locks,
                db: Arc::clone(core.db()?),
                trash: core.trash_store()?,
                snapshots: core.snapshot_manager(),
                downloader: core.downloader.clone(),
            })
        })
        .await
    }
}
