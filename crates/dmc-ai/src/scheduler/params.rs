//! 冻结工具参数校验及从可信注册记录解析读写目标。

use std::{path::Path, sync::Arc};

use dmc_core::mc::{clones::clone_root_for_instance, InstanceSubdirKind};
use dmc_core::security::{evaluate_risk, RiskTarget};
use dmc_core::storage::{validate_id, InstanceStore};
use dmc_core::{AppCore, DmcError, DmcResult, RiskLevel};
use serde_json::Value;

use super::{AccessMode, TargetKey};
use crate::llm_sse::StreamToolCall;
use crate::tools::{decode_tool_name, FrozenTools};

/// 可信目标标识及该操作关联的屏障键。
pub(super) struct Target {
    /// 该调用需要等待或占用的资源键。
    pub(super) keys: Vec<TargetKey>,
    /// 解析后的源正式实例。
    pub(super) instance: Option<String>,
    /// 解析后的隔离副本。
    pub(super) clone: Option<String>,
}

/// 从模型工具名解码启动器命令。
pub(super) fn command(call: &StreamToolCall) -> String {
    decode_tool_name(&call.name).unwrap_or_else(|| call.name.clone())
}

/// 返回命令所需的读写屏障。
pub(super) fn access(command: &str) -> AccessMode {
    match command {
        "instance.clone"
        | "instance.apply_clone"
        | "instance.discard_clone"
        | "mod.install"
        | "mod.toggle"
        | "mod.remove"
        | "mc.launch"
        | "mc.stop"
        | "workspace.edit" => AccessMode::Mutating,
        _ => AccessMode::ReadOnly,
    }
}

/// 对照冻结的工具定义校验模型的原始参数。
pub(super) fn validate(tools: &FrozenTools, name: &str, args: &Value) -> DmcResult<()> {
    let schema = tools
        .parameters(name)
        .ok_or_else(|| DmcError::invalid_params("工具不在已冻结的工具表内"))?;
    let args = args
        .as_object()
        .ok_or_else(|| DmcError::invalid_params("工具入参必须为 JSON 对象"))?;
    let required_present = |required: &Value| {
        required
            .as_array()
            .into_iter()
            .flatten()
            .all(|key| key.as_str().is_some_and(|key| args.contains_key(key)))
    };
    for key in schema["required"].as_array().into_iter().flatten() {
        if !args.contains_key(key.as_str().unwrap_or_default()) {
            return Err(DmcError::invalid_params(format!("缺少必填字段 {key}")));
        }
    }
    if let Some(alternatives) = schema["oneOf"].as_array() {
        if alternatives
            .iter()
            .filter(|rule| required_present(&rule["required"]))
            .count()
            != 1
        {
            return Err(DmcError::invalid_params(
                "必须且只能指定 instance_id 或 clone_id",
            ));
        }
    }
    for (key, value) in args {
        if !valid_value(&schema["properties"][key], value) {
            return Err(
                DmcError::invalid_params(format!("工具字段 {key} 不符合定义"))
                    .with_hint(format!("允许的定义：{}", schema["properties"][key])),
            );
        }
        if (key.ends_with("_id") || key == "run_id") && value.is_string() {
            validate_id(value.as_str().unwrap_or_default())?;
        }
    }
    Ok(())
}

fn valid_value(schema: &Value, value: &Value) -> bool {
    let valid_type = match schema["type"].as_str() {
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("integer") => value.as_u64().is_some_and(|n| {
            n >= schema["minimum"].as_u64().unwrap_or_default() && usize::try_from(n).is_ok()
        }),
        Some("array") => value
            .as_array()
            .is_some_and(|items| items.iter().all(|item| valid_value(&schema["items"], item))),
        _ => false,
    };
    valid_type
        && schema["enum"]
            .as_array()
            .is_none_or(|items| items.contains(value))
}

struct TargetIds {
    instance: Option<String>,
    clone: Option<String>,
    run: Option<String>,
}

/// 整批校验参数，仅把解析目标所需的标识交给阻塞线程。
pub(super) async fn resolve_batch(
    core: Arc<AppCore>,
    tools: &FrozenTools,
    calls: &[StreamToolCall],
) -> DmcResult<Vec<(String, DmcResult<Target>)>> {
    let requests: Vec<_> = calls
        .iter()
        .map(|call| {
            let args = &call.arguments;
            let ids = validate(tools, &call.name, args).map(|()| TargetIds {
                instance: args["instance_id"].as_str().map(str::to_owned),
                clone: args["clone_id"].as_str().map(str::to_owned),
                run: args["run_id"].as_str().map(str::to_owned),
            });
            (command(call), ids)
        })
        .collect();
    crate::blocking::run(move || {
        Ok(requests
            .into_iter()
            .map(|(name, ids)| {
                let target = ids.and_then(|ids| resolve(&core, &name, ids));
                (name, target)
            })
            .collect())
    })
    .await
}

fn resolve(core: &AppCore, name: &str, ids: TargetIds) -> DmcResult<Target> {
    let TargetIds {
        mut instance,
        mut clone,
        run,
    } = ids;
    if let Some(run_id) = run.as_deref() {
        let run = core
            .db()?
            .get_run(run_id)?
            .ok_or_else(|| DmcError::not_found("未找到指定运行"))?;
        instance = Some(run.instance_id);
        clone = run.clone_id;
    }
    if let Some(id) = &clone {
        let data = &core.paths()?.data_root;
        if instance.is_none() {
            instance = Some(
                InstanceStore::new(core.paths()?.clone(), std::sync::Arc::clone(core.db()?))?
                    .load_clone_with_fingerprint(id)?
                    .0
                    .id,
            );
        }
        clone_root_for_instance(data, instance.as_deref().unwrap_or_default(), id)?;
    }
    let mut keys = vec![match (&clone, &instance) {
        (Some(id), _) => TargetKey::Clone(id.to_ascii_lowercase()),
        (_, Some(id)) => TargetKey::Instance(id.to_ascii_lowercase()),
        _ => TargetKey::Global,
    }];
    if matches!(name, "instance.apply_clone" | "instance.diff_clone") {
        if let Some(id) = &instance {
            keys.push(TargetKey::Instance(id.to_ascii_lowercase()));
        }
    }
    Ok(Target {
        keys,
        instance,
        clone,
    })
}

/// 判定实际目标路径的风险等级。
pub(super) fn risk(
    core: &AppCore,
    name: &str,
    args: &Value,
    target: &Target,
) -> DmcResult<RiskLevel> {
    if name == "goal.update" {
        return Ok(RiskLevel::Safe);
    }
    let Some(instance) = target.instance.as_deref() else {
        return evaluate_risk(name, RiskTarget::NoPath);
    };
    let root = match &target.clone {
        Some(id) => clone_root_for_instance(&core.paths()?.data_root, instance, id)?,
        None => core.resolve_instance_subdir(instance, InstanceSubdirKind::Root)?,
    };
    let relative = args["rel_path"].as_str().map(Path::new);
    if matches!(name, "mod.toggle" | "mod.remove")
        && relative.is_some_and(|path| {
            path.strip_prefix("mods").ok().is_none_or(|rest| {
                rest.components().count() != 1 || rest.to_string_lossy().contains(['/', '\\'])
            })
        })
    {
        return Err(DmcError::sandbox_violation("模组路径必须位于 mods 目录下"));
    }
    let level = evaluate_risk(
        name,
        RiskTarget::Instance {
            root: &root,
            relative,
            is_clone: target.clone.is_some(),
        },
    )?;
    if level == RiskLevel::Safe
        && (name == "instance.apply_clone" || (name == "mod.remove" && target.clone.is_none()))
    {
        return Ok(RiskLevel::Confirm);
    }
    Ok(level)
}

#[cfg(test)]
#[path = "../tests/tool_schemas.rs"]
mod tests;
