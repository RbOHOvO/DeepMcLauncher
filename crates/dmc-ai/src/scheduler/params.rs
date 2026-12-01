//! 冻结工具参数校验及从可信注册记录解析读写目标。

use std::sync::Arc;

use dmc_core::mc::clones::clone_root_for_instance;
use dmc_core::storage::{validate_id, InstanceStore};
use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::Value;

use super::{policy, TargetKey};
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
    if tools
        .tool_to_cmd
        .get(name)
        .is_some_and(|cmd| tools.mcp_binding(cmd).is_some())
    {
        return Ok(());
    }
    if let Some(alternatives) = schema["oneOf"].as_array() {
        if alternatives
            .iter()
            .filter(|rule| {
                required_present(&rule["required"])
                    && rule["properties"].as_object().is_none_or(|properties| {
                        properties.iter().all(|(key, schema)| {
                            schema.get("const").is_none_or(|v| args.get(key) == Some(v))
                        }) && (rule["additionalProperties"] != false
                            || args.keys().all(|key| properties.contains_key(key)))
                    })
            })
            .count()
            != 1
        {
            if name == "mod__bisect" {
                return Err(DmcError::invalid_params(
                    "字段必须与二分操作的 action 定义完全匹配。",
                ));
            }
            let choices: Vec<&str> = alternatives
                .iter()
                .filter_map(|rule| rule["required"].as_array()?.first()?.as_str())
                .collect();
            let msg = if choices.is_empty() {
                "必须且只能指定 instance_id 或 clone_id".to_owned()
            } else {
                format!("必须且只能指定 {} 之一", choices.join(" / "))
            };
            return Err(DmcError::invalid_params(msg));
        }
    }
    for (key, value) in args {
        if !valid_value(&schema["properties"][key], value) {
            return Err(
                DmcError::invalid_params(format!("工具字段 {key} 不符合定义"))
                    .with_hint(format!("允许的定义：{}", schema["properties"][key])),
            );
        }
        if is_launcher_entity_id_key(key) && value.is_string() {
            validate_id(value.as_str().unwrap_or_default())?;
        }
    }
    Ok(())
}

fn is_launcher_entity_id_key(key: &str) -> bool {
    matches!(
        key,
        "baseline_run_id"
            | "trial_run_id"
            | "trial_id"
            | "campaign_id"
            | "instance_id"
            | "clone_id"
            | "run_id"
            | "artifact_id"
            | "snapshot_id"
            | "account_id"
            | "id"
    )
}

fn valid_value(schema: &Value, value: &Value) -> bool {
    let valid_type = match schema["type"].as_str() {
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("object") => value.is_object(),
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

#[derive(Default)]
struct TargetIds {
    instance: Option<String>,
    clone: Option<String>,
    run: Option<String>,
}

fn extract_target_ids(cmd: &str, args: &Value) -> DmcResult<TargetIds> {
    let params = if cmd == "launcher.invoke" {
        args.get("params").filter(|v| v.is_object())
    } else {
        Some(args)
    };
    let Some(params) = params else {
        return Ok(TargetIds::default());
    };
    let mut explicit_ids = [
        params.get("instance_id").and_then(Value::as_str),
        params.get("id").and_then(Value::as_str),
        params
            .get("config")
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty());
    let instance = explicit_ids.next();
    if explicit_ids.any(|id| Some(id) != instance) {
        return Err(DmcError::invalid_params(
            "请求中存在相互冲突的版本标识字段（instance_id / id / config.id）。",
        ));
    }
    let instance = instance.map(str::to_owned);
    let clone = params
        .get("clone_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if cmd == "content.install"
        || (cmd == "launcher.invoke"
            && args.get("command").and_then(Value::as_str) == Some("content.install"))
    {
        let kind = params
            .get("content_kind")
            .or_else(|| params.get("project_type"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind == "modpack" && (instance.is_some() || clone.is_some()) {
            return Err(DmcError::invalid_params(
                "安装整合包会自动新建独立版本，请勿传入 instance_id 或 clone_id。",
            ));
        }
        if !kind.is_empty() && kind != "modpack" && instance.is_none() && clone.is_none() {
            return Err(DmcError::invalid_params(
                "安装模组/光影/资源包/数据包必须指定 instance_id 或 clone_id。",
            ));
        }
    }
    let run = params
        .get("run_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    for id in [&instance, &clone, &run].into_iter().flatten() {
        validate_id(id)?;
    }
    Ok(TargetIds {
        instance,
        clone,
        run,
    })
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
            let cmd = tools.command_for_tool(&call.name);
            let is_mcp = tools.mcp_binding(&cmd).is_some();
            let ids = validate(tools, &call.name, args).and_then(|()| {
                if is_mcp {
                    return Ok(TargetIds::default());
                }
                if cmd == "launcher.invoke" {
                    let inner = args.get("command").and_then(Value::as_str).unwrap_or("");
                    policy::validate_launcher_command(tools, inner)?;
                }
                extract_target_ids(&cmd, args)
            });
            (cmd, ids)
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
        if instance.as_ref().is_some_and(|id| *id != run.instance_id)
            || clone
                .as_ref()
                .is_some_and(|id| run.clone_id.as_ref() != Some(id))
            || (instance.is_some() && clone.is_none() && run.clone_id.is_some())
        {
            return Err(DmcError::invalid_params("指定的运行不属于所选版本或副本。"));
        }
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

#[cfg(test)]
#[path = "../tests/tool_schemas.rs"]
mod tests;
