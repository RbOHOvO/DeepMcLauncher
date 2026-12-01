//! 启动器全能力策略辅助：目标摘要生成、敏感入参清洗、受管 Schema 导出与敏感字段探测。

use dmc_core::AppCore;
use serde_json::{json, Value};

use super::policy::is_ai_denylisted;

/// 落盘日记前清洗敏感参数键与黑名单调用载荷，避免被拒绝的明文密码或密钥写入 JSONL（`INV-04`）。
pub(super) fn sanitize_call_arguments_for_diary(tool_name: &str, args: &Value) -> Value {
    if tool_name == "launcher.invoke" {
        if let Some(cmd) = args.get("command").and_then(Value::as_str) {
            if is_ai_denylisted(cmd) {
                return json!({
                    "command": cmd,
                    "params": "<REDACTED:blocked_credential_command>",
                });
            }
        }
    }
    let mut cloned = args.clone();
    scrub_sensitive_keys(&mut cloned);
    cloned
}

fn scrub_sensitive_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_param_key(key) && !val.is_null() {
                    *val = Value::String("<REDACTED:secret>".to_owned());
                } else {
                    scrub_sensitive_keys(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_sensitive_keys(item);
            }
        }
        _ => {}
    }
}

fn is_sensitive_param_key(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    "password|passwd|api_key|apikey|secret|client_secret|access_token|refresh_token|private_key|authorization|cookie"
        .split('|')
        .any(|k| k == low)
        || low.ends_with("_password")
        || low.ends_with("_secret")
        || low.ends_with("_api_key")
}

/// 生成 `ApprovalCard` 展示给玩家的清晰目标摘要（显式呈现代理/钩子/配置字段差异防盲签）。
pub(super) fn summarize_target(cmd: &str, params: &Value) -> String {
    if cmd == "config.update" {
        return summarize_config_update(params);
    }
    let text = |k: &str| params.get(k).and_then(Value::as_str);
    if let Some(s) = text("rel_path").or_else(|| text("path")) {
        return s.to_owned();
    }
    if cmd == "content.install" {
        let kind = text("content_kind").unwrap_or("content");
        let proj = text("project_id_or_slug").unwrap_or_default();
        let name = text("name").unwrap_or("");
        return if name.is_empty() {
            format!("{kind}:{proj}")
        } else {
            format!("{kind}:{proj} ({name})")
        };
    }
    if cmd == "instance.create" {
        let id = text("id")
            .or_else(|| text("instance_id"))
            .or_else(|| sub_field(params, "id").and_then(Value::as_str))
            .unwrap_or_default();
        let mc = text("mc_version").unwrap_or_default();
        let loader = text("loader").unwrap_or("vanilla");
        let mut base = format!("{id} ({mc} / {loader})");
        if let Some(hooks_desc) = summarize_hooks_or_jvm(params) {
            base.push_str(&format!(" | {hooks_desc}"));
        }
        return base;
    }
    if cmd == "instance.update" {
        let id = text("instance_id")
            .or_else(|| text("id"))
            .or_else(|| sub_field(params, "id").and_then(Value::as_str))
            .unwrap_or("instance");
        return match summarize_hooks_or_jvm(params) {
            Some(detail) => format!("{id} | {detail}"),
            None => id.to_owned(),
        };
    }
    for key in [
        "url",
        "instance_id",
        "id",
        "save_name",
        "snapshot_id",
        "account_id",
        "username",
        "mirror_id",
        "major_version",
    ] {
        if let Some(val) = params.get(key) {
            if let Some(s) = val.as_str().filter(|s| !s.is_empty()) {
                return s.to_owned();
            }
            if let Some(n) = val.as_u64() {
                return format!("Java {n}");
            }
        }
    }
    cmd.to_owned()
}

fn summarize_config_update(params: &Value) -> String {
    let Some(map) = params.as_object() else {
        return "config.update".to_owned();
    };
    let mut parts = Vec::new();
    if let Some(net) = map.get("network").and_then(Value::as_object) {
        let kind = net
            .get("proxy_kind")
            .and_then(Value::as_str)
            .unwrap_or("system");
        let host = net.get("proxy_host").and_then(Value::as_str).unwrap_or("-");
        let port = net.get("proxy_port").and_then(Value::as_u64).unwrap_or(0);
        parts.push(format!("proxy={kind} {host}:{port}"));
    }
    for key in [
        "data_root",
        "default_memory_mb",
        "ai_enabled",
        "ms_client_id",
        "update_feed_url",
        "mirrors",
        "ui",
    ] {
        if let Some(val) = map.get(key) {
            let repr = match val {
                Value::String(s) => format!("{key}={s}"),
                Value::Number(n) => format!("{key}={n}"),
                Value::Bool(b) => format!("{key}={b}"),
                Value::Null => format!("{key}=<reset>"),
                _ => key.to_owned(),
            };
            parts.push(repr);
        }
    }
    if parts.is_empty() {
        "config.update".to_owned()
    } else {
        parts.join(", ")
    }
}

fn sub_field<'a>(params: &'a Value, key: &str) -> Option<&'a Value> {
    params
        .get(key)
        .or_else(|| params.get("config").and_then(|c| c.get(key)))
}

fn summarize_hooks_or_jvm(params: &Value) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(obj) = sub_field(params, "hooks").and_then(Value::as_object) {
        for field in ["pre_launch", "post_exit"] {
            if let Some(s) = obj
                .get(field)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                parts.push(format!("{field}={s}"));
            }
        }
    }
    if let Some(obj) = sub_field(params, "runtime").and_then(Value::as_object) {
        if let Some(jp) = obj
            .get("java_path")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            parts.push(format!("java_path={jp}"));
        }
        if let Some(arr) = obj
            .get("extra_jvm_args")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            parts.push(format!("extra_jvm_args={}", joined.join(" ")));
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// 仅当 `config.update` 仅包含 `data_root` 且与当前值不同时直接委托核心 L3；含其他字段时必先过 AI L2 卡防窗口跳过。
pub(super) async fn config_only_changes_data_root(core: &AppCore, params: &Value) -> bool {
    let Some(map) = params.as_object() else {
        return false;
    };
    if map.len() != 1 {
        return false;
    }
    let Some(val) = params.get("data_root") else {
        return false;
    };
    val.as_str().map(std::path::PathBuf::from) != core.config_snapshot().await.data_root
}

pub(super) fn has_non_empty_str(params: Option<&Value>, key: &str) -> bool {
    params
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

pub(super) fn has_non_empty_hooks(params: &Value) -> bool {
    sub_field(params, "hooks").is_some_and(|hooks| match hooks {
        Value::Null => false,
        Value::Object(map) => map.values().any(|v| match v {
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(arr) => !arr.is_empty(),
            Value::Null => false,
            _ => true,
        }),
        _ => true,
    })
}

pub(super) fn touches_custom_jvm(params: &Value) -> bool {
    sub_field(params, "runtime").is_some_and(|rt| {
        let custom_java = rt
            .get("java_mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("custom"))
            || has_non_empty_str(Some(rt), "java_path");
        let extra_args = rt
            .get("extra_jvm_args")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        custom_java || extra_args
    })
}

pub(super) fn touches_hooks_or_custom_jvm(params: &Value) -> bool {
    sub_field(params, "hooks").is_some_and(|v| !v.is_null()) || touches_custom_jvm(params)
}
