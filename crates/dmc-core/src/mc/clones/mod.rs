//! 管理物理隔离测试副本的身份、生命周期与试跑验证状态。
//!
//! 副本隔离文件修改与试跑崩溃。JVM 仍以当前用户身份运行，副本不提供系统级进程沙盒。

mod apply;
mod copy;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::content::inspector::InspectInstanceRequest;
use crate::mc::SharedPool;
use crate::storage::{clone_io, validate_id, AppDb, InstanceLockManager};
use crate::InstanceConfig;
use crate::{DmcError, DmcResult, RunState};

/// 比较、选择和应用副本所需的公开接口。
pub use apply::*;

/// 副本文件实际使用的隔离策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloneCopyStrategy {
    /// 所有适用文件均成功使用系统写时复制。
    CopyOnWrite,
    /// 所有适用文件均独立复制。
    IndependentCopy,
    /// 同时使用系统写时复制和独立复制。
    Mixed,
}

/// 建立副本时记录的正式实例基线和验证状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CloneMeta {
    /// 元数据格式版本。
    pub schema_version: u32,
    /// 副本标识。
    pub clone_id: String,
    /// 源正式实例标识。
    pub source_instance_id: String,
    /// 拷贝时的正式实例修订号。
    pub base_mutation_rev: u64,
    /// 创建时间（Unix 秒）。
    pub created_at: i64,
    /// 拷贝采用的隔离策略。
    pub copy_strategy: CloneCopyStrategy,
    /// 拷贝时的源文件 SHA-256。
    pub baseline_fingerprints: BTreeMap<String, String>,
    /// 是否记录过一次有效试跑验证。
    pub trial_verified: bool,
    /// 最近一次标记通过验证的运行标识。
    pub last_trial_run_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct CloneState {
    #[serde(flatten)]
    meta: CloneMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_fingerprints: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_trial_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_fingerprints: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    consumed_trial_run_ids: BTreeSet<String>,
}

/// 判断路径是否属于副本可合并的玩家文件范围。
pub(crate) fn is_clone_player_path(rel: &str) -> bool {
    copy::is_player_path(rel)
}

const META: &str = "clone_meta.json";
const INSTANCE: &str = "instance.toml";
const MAX_META_BYTES: u64 = 16 * 1024 * 1024;

/// 在正式实例互斥锁内创建隔离副本，允许玩家继续运行正式游戏。
pub async fn create_clone(data_root: &Path, instance_id: &str) -> DmcResult<CloneMeta> {
    let guard = InstanceLockManager.acquire(instance_id).await?;
    let (data_root, id) = (data_root.to_owned(), instance_id.to_owned());
    blocking(move || {
        let _guard = guard;
        create_with_quota(&data_root, &id, None)
    })
    .await
}

fn create_with_quota(data_root: &Path, id: &str, quota: Option<u64>) -> DmcResult<CloneMeta> {
    let source = checked_root(data_root, "instances", id)?;
    require_idle(&source)?;
    let original_config = clone_io::read_config(&source)?;
    let (config, rev) = copy::disable_hooks(&original_config, id)?;
    let parent = data_root.join("clones");
    clone_io::ensure_tree(data_root, &["clones"])?;
    let clone_id = format!("clone_{}", Ulid::new());
    let temporary = format!(".creating-{clone_id}");
    let staging = parent.join(&temporary);
    fs::create_dir(&staging)?;
    (|| {
        let copied = copy::copy_tree(&source, &staging, &original_config, &config, quota)?;
        let meta = CloneMeta {
            schema_version: 1,
            clone_id: clone_id.clone(),
            source_instance_id: id.to_owned(),
            base_mutation_rev: rev,
            created_at: chrono::Utc::now().timestamp(),
            copy_strategy: copied.strategy,
            baseline_fingerprints: copied.fingerprints,
            trial_verified: false,
            last_trial_run_id: None,
        };
        save_state(
            &staging,
            &CloneState {
                meta: meta.clone(),
                verified_fingerprints: None,
                pending_trial_run_id: None,
                launch_fingerprints: None,
                consumed_trial_run_ids: BTreeSet::new(),
            },
        )?;
        clone_io::publish(&parent, &temporary, &clone_id)?;
        Ok(meta)
    })()
    .inspect_err(|_| {
        let _ = clone_io::remove_dir(&staging);
    })
}

/// 解析并验证指定实例持有的副本目录。调用方在使用时持有副本锁。
pub fn clone_root_for_instance(
    data_root: &Path,
    instance_id: &str,
    clone_id: &str,
) -> DmcResult<PathBuf> {
    validate_id(instance_id)?;
    let (root, state) = load_state(data_root, clone_id)?;
    if state.meta.source_instance_id != instance_id {
        return Err(DmcError::sandbox_violation("副本不属于指定实例。"));
    }
    Ok(root)
}

/// 判断指定副本目录是否为托管 M3 副本（规范 `clone_<ULID>` 且含 `clone_meta.json`）。
pub(crate) fn has_managed_clone_meta(data_root: &Path, clone_id: &str) -> bool {
    validate_clone_id(clone_id).is_ok()
        && data_root.join("clones").join(clone_id).join(META).is_file()
}

/// 在副本试启动前采样玩家文件与配置指纹，供进程退出时验真是否事后篡改。
pub(crate) fn snapshot_clone_fingerprints(
    data_root: &Path,
    clone_id: &str,
) -> DmcResult<Option<BTreeMap<String, String>>> {
    if !has_managed_clone_meta(data_root, clone_id) {
        return Ok(None);
    }
    let (root, _) = load_state(data_root, clone_id)?;
    Ok(Some(copy::fingerprints(&root, true)?))
}

/// 在副本锁内登记本次试启动的 `run_id` 与启动时刻文件指纹，清除旧验证标。
pub(crate) fn record_pending_trial(
    data_root: &Path,
    clone_id: &str,
    run_id: &str,
    launch_fingerprints: BTreeMap<String, String>,
) -> DmcResult<()> {
    validate_id(run_id)?;
    let (root, mut state) = load_state(data_root, clone_id)?;
    state.pending_trial_run_id = Some(run_id.to_owned());
    state.launch_fingerprints = Some(launch_fingerprints);
    state.verified_fingerprints = None;
    state.meta.trial_verified = false;
    save_state(&root, &state)
}

/// 在副本锁内将全部文件哈希与持久化放入阻塞池，严验退出码/受控停机、防旧运行重放与启动时刻指纹一致。
pub async fn mark_trial_verified(
    data_root: &Path,
    clone_id: &str,
    run_id: &str,
    db: &AppDb,
) -> DmcResult<CloneMeta> {
    validate_id(run_id)?;
    validate_clone_id(clone_id)?;
    let guard = InstanceLockManager.acquire_for_clone(clone_id, db).await?;
    let run = db.get_run(run_id)?;
    let latest_run_id = db.latest_clone_run_id(clone_id)?;
    let (data_root, clone_id, run_id) =
        (data_root.to_owned(), clone_id.to_owned(), run_id.to_owned());
    blocking(move || {
        let _guard = guard;
        let (root, mut state) = load_state(&data_root, &clone_id)?;
        let run = run
            .filter(|run| {
                run.is_clone
                    && run.clone_id.as_deref() == Some(clone_id.as_str())
                    && run.instance_id == state.meta.source_instance_id
                    && run.state == RunState::Exited
                    && run.pid.is_some()
            })
            .ok_or_else(|| DmcError::invalid_params("运行记录不是此副本已结束的试启动。"))?;
        let passed_exit = run.exit_code == Some(0) || run.stopped_by_user;
        if !passed_exit {
            if state.pending_trial_run_id.as_deref() == Some(run_id.as_str()) {
                clear_trial_state(&mut state, Some(run_id));
                save_state(&root, &state)?;
            }
            return Err(DmcError::invalid_params(
                "副本试启动非正常退出，无法标记为已验证。",
            ));
        }
        let current = copy::fingerprints(&root, true)?;
        if state.consumed_trial_run_ids.contains(&run_id)
            || state.meta.last_trial_run_id.as_deref() == Some(run_id.as_str())
        {
            if state.meta.last_trial_run_id.as_deref() != Some(run_id.as_str())
                || latest_run_id.as_deref() != Some(run_id.as_str())
            {
                return Err(DmcError::invalid_params(
                    "不能复用已消费的历史试启动记录验证后续改动。",
                ));
            }
            let still_valid = state.verified_fingerprints.as_ref() == Some(&current);
            if state.meta.trial_verified != still_valid {
                state.meta.trial_verified = still_valid;
                if !still_valid {
                    state.verified_fingerprints = None;
                }
                save_state(&root, &state)?;
            }
            return Ok(state.meta);
        }
        if let Some(pending) = state.pending_trial_run_id.as_deref() {
            if pending != run_id {
                return Err(DmcError::invalid_params(
                    "运行记录与最近一次待验证试启动不匹配。",
                ));
            }
            let matches_launch = state.launch_fingerprints.as_ref() == Some(&current);
            clear_trial_state(&mut state, Some(run_id.clone()));
            if matches_launch {
                stamp_verified(&mut state, run_id, current);
            }
            save_state(&root, &state)?;
            return Ok(state.meta);
        }
        if latest_run_id.as_deref() != Some(run_id.as_str()) {
            return Err(DmcError::invalid_params(
                "只能使用该副本最近一次试启动记录进行验证。",
            ));
        }
        state.consumed_trial_run_ids.insert(run_id.clone());
        stamp_verified(&mut state, run_id, current);
        save_state(&root, &state)?;
        Ok(state.meta)
    })
    .await
}

fn clear_trial_state(state: &mut CloneState, consumed: Option<String>) {
    state.pending_trial_run_id = None;
    state.launch_fingerprints = None;
    state.verified_fingerprints = None;
    state.meta.trial_verified = false;
    if let Some(run_id) = consumed {
        state.consumed_trial_run_ids.insert(run_id);
    }
}

fn stamp_verified(state: &mut CloneState, run_id: String, current: BTreeMap<String, String>) {
    state.verified_fingerprints = Some(current);
    state.meta.trial_verified = true;
    state.meta.last_trial_run_id = Some(run_id);
}

/// 在副本锁内删除闲置副本及其试跑文件。
pub async fn discard_clone(data_root: &Path, clone_id: &str, db: &AppDb) -> DmcResult<()> {
    validate_clone_id(clone_id)?;
    let guard = InstanceLockManager.acquire_for_clone(clone_id, db).await?;
    let (root, _) = load_state(data_root, clone_id)?;
    blocking(move || {
        let _guard = guard;
        destroy(&root)
    })
    .await
}

fn checked_root(data_root: &Path, group: &str, id: &str) -> DmcResult<PathBuf> {
    validate_id(id)?;
    let root = data_root.join(group).join(id);
    for path in [data_root.to_owned(), data_root.join(group), root.clone()] {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || clone_io::is_link(&meta) {
            return Err(DmcError::sandbox_violation(
                "实例和副本必须位于真实目录内。",
            ));
        }
    }
    clone_io::check_root(data_root, group, id)?;
    Ok(root)
}

/// 核验副本标识为创建时生成的规范单段 ID。
pub(crate) fn validate_clone_id(id: &str) -> DmcResult<()> {
    if !id.strip_prefix("clone_").is_some_and(|suffix| {
        Ulid::from_string(suffix).is_ok_and(|ulid| ulid.to_string() == suffix)
    }) {
        return Err(DmcError::sandbox_violation("无效的副本标识。"));
    }
    Ok(())
}

fn load_state(data_root: &Path, id: &str) -> DmcResult<(PathBuf, CloneState)> {
    validate_clone_id(id)?;
    let root = checked_root(data_root, "clones", id)?;
    let state: CloneState =
        serde_json::from_slice(&clone_io::read_meta(&root, META, MAX_META_BYTES)?)?;
    if state.meta.schema_version != 1 || state.meta.clone_id != id {
        return Err(DmcError::sandbox_violation("副本元数据与目标不匹配。"));
    }
    validate_id(&state.meta.source_instance_id)?;
    Ok((root, state))
}

fn save_state(root: &Path, state: &CloneState) -> DmcResult<()> {
    let bytes = serde_json::to_vec(state)?;
    if bytes.len() as u64 > MAX_META_BYTES {
        return Err(DmcError::invalid_params("副本的文件指纹清单过大。"));
    }
    clone_io::replace_meta(root, META, &bytes)
}

fn require_idle(root: &Path) -> DmcResult<()> {
    let pending = root.join(".dmc/pending_op.json");
    match fs::symlink_metadata(pending) {
        Ok(_) => Err(DmcError::instance_busy("正式实例有待恢复的文件操作。")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn destroy(root: &Path) -> DmcResult<()> {
    let parent = root.parent().expect("副本位于克隆根目录下");
    let id = root
        .file_name()
        .and_then(|name| name.to_str())
        .expect("副本 ID 已核验");
    let retired = format!(".discarding-{id}");
    // 先停止通过原 ID 寻址；遇到文件占用时，重试清理也不会再次应用到正式实例。
    clone_io::publish(parent, id, &retired)?;
    clone_io::remove_dir(&parent.join(retired))?;
    clone_io::sync_dir(parent)
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|err| DmcError::internal(format!("副本任务中止：{err}")))?
}

/// 构造隔离副本的离线体检输入。
pub(crate) fn inspect_request(
    pool: &SharedPool,
    root: &Path,
    config: InstanceConfig,
) -> DmcResult<InspectInstanceRequest> {
    copy::build_inspect_request(pool, root, config)
}

fn full_status(verified: bool) -> (CloneVerificationStatus, Option<String>) {
    if verified {
        (CloneVerificationStatus::VerifiedFull, None)
    } else {
        (
            CloneVerificationStatus::NotTrialVerified,
            Some("当前副本未经试启动验证".into()),
        )
    }
}
