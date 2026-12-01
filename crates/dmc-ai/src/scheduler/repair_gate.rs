//! Authorize repair writes against the actual command, target and current branch's clone ledger.

use std::collections::BTreeMap;
use std::io::{Read, Seek};

use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

use super::{params::Target, policy, AccessMode, BatchContext};
use crate::{diary::SessionDiary, tools::FrozenTools};

async fn load_branch_clones(diary: &mut SessionDiary) -> DmcResult<BTreeMap<String, String>> {
    let length = diary.offsets().1;
    let mut file = diary.file().try_clone()?;
    crate::blocking::run(move || {
        file.rewind()?;
        let (events, torn) = crate::diary_resume::read(file.take(length))?;
        if torn {
            return Err(DmcError::conflict("会话历史未完整落盘。"));
        }
        Ok(crate::runtime::branch_clones(&events))
    })
    .await
}

pub(super) async fn check(
    turn: &BatchContext<'_>,
    tools: &FrozenTools,
    name: &str,
    args: &Value,
    target: &Target,
) -> DmcResult<()> {
    let writes = policy::effective_access(tools, name, args) == AccessMode::Mutating;
    if let Some(clone_id) = target
        .clone
        .as_ref()
        .filter(|_| writes || name == "mod.bisect")
    {
        let owners = turn
            .branch_clones
            .get_or_try_init(|| async {
                let mut diary = turn.diary.lock().await;
                load_branch_clones(&mut diary).await
            })
            .await?;
        if owners
            .get(clone_id)
            .is_none_or(|owner| Some(owner) != target.instance.as_ref())
        {
            return Err(DmcError::sandbox_violation(
                "此操作仅允许用于当前会话分支创建的副本。",
            ));
        }
    }
    let Some(repair) = turn.repair.filter(|_| writes) else {
        return Ok(());
    };
    let (cmd, params) = policy::effective_command(name, args);
    if repair.instance_id.is_some() && repair.instance_id == target.instance {
        if cmd == "instance.clone" && target.clone.is_none() {
            return Ok(());
        }
        if target
            .clone
            .as_ref()
            .is_some_and(|id| repair.clone_ids.contains(id))
            && (cmd == "mc.stop"
                || params.and_then(|p| p["clone_id"].as_str()) == target.clone.as_deref())
            && writes_to_clone(cmd)
        {
            return Ok(());
        }
    }
    Err(DmcError::sandbox_violation(
        "崩溃排错仅允许在当前分支绑定的副本中修改和试跑；请先创建隔离副本。",
    ))
}

/// Core commands may ignore a clone_id field. Only these implementations commit to the resolved clone.
fn writes_to_clone(cmd: &str) -> bool {
    matches!(
        cmd,
        "instance.apply_clone"
            | "instance.discard_clone"
            | "mod.bisect"
            | "workspace.edit"
            | "workspace.write"
            | "workspace.delete"
            | "content.install"
            | "mod.install"
            | "mod.remove"
            | "mod.toggle"
            | "mc.launch"
            | "mc.stop"
    )
}
