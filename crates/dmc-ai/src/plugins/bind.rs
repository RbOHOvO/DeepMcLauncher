//! 插件配置校验、来源绑定的敏感项合并与脱敏视图构造。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::storage::validate_id;
use dmc_core::{DmcError, DmcResult};
use url::Url;

use super::transport_credentials::{secret_query, validate_stdio_args};
use super::{McpServerRecord, McpServerSafeView, McpTransport, SecretEntryInput, SkillRecord};
use crate::diary::{now, SessionScope};

const MAX_SKILL_BYTES: usize = 16 * 1024;
const MAX_MCP_ARGS: usize = 32;
const MAX_SECRET_ENTRIES: usize = 32;

/// 校验插件/服务器/技能 ID（仅允许小写安全 slug，便于确定性编码为 OpenAI 工具名）。
pub fn validate_plugin_id(id: &str) -> DmcResult<String> {
    let trimmed = id.trim().to_ascii_lowercase();
    validate_id(&trimmed)?;
    if trimmed.len() > 48
        || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        || trimmed.contains("__")
    {
        return Err(DmcError::invalid_params(
            "标识仅允许 1–48 位小写字母、数字、单下划线或连字符，且不能包含双下划线。",
        ));
    }
    Ok(trimmed)
}

fn parse_mcp_http_url(raw: &str) -> DmcResult<Url> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|_| DmcError::invalid_params("MCP 服务地址必须为有效的 HTTP(S) URL。"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || secret_query(&parsed)
    {
        return Err(DmcError::invalid_params(
            "MCP 服务地址仅支持不含凭据或片段的 HTTP(S) 地址。请将密钥配置为加密 headers 请求头，保存至 credentials.enc。",
        ));
    }
    Ok(parsed)
}

/// 校验 HTTP MCP 地址（仅限不含内嵌账密与片段的 `http`/`https` 地址）。
pub fn validate_mcp_http_url(raw: &str) -> DmcResult<String> {
    let trimmed = raw.trim();
    let _ = parse_mcp_http_url(trimmed)?;
    Ok(trimmed.to_owned())
}

/// 校验即将序列化到公开清单的传输字段，包括从旧版本清单继承的配置。
pub(crate) fn validate_plaintext_transport(transport: &McpTransport) -> DmcResult<()> {
    match transport {
        McpTransport::Http { url, .. } => parse_mcp_http_url(url).map(drop),
        McpTransport::Stdio { args, .. } => validate_stdio_args(args),
    }
}

/// 计算 HTTP MCP 地址的规范化协议、主机与有效端口（忽略路径与查询串）。
pub fn mcp_http_canonical_origin(raw: &str) -> DmcResult<String> {
    let parsed = parse_mcp_http_url(raw)?;
    let host = parsed
        .host()
        .ok_or_else(|| DmcError::invalid_params("MCP 服务地址缺少有效主机名。"))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| DmcError::invalid_params("MCP 服务地址缺少有效端口。"))?;
    Ok(format!("{}://{host}:{port}", parsed.scheme()))
}

/// 计算 MCP 传输配置的凭据绑定指纹：HTTP 绑定规范化 origin，Stdio 绑定规范化 `(command, args)`。
pub fn mcp_transport_binding_key(transport: &McpTransport) -> DmcResult<String> {
    match transport {
        McpTransport::Http { url, .. } => Ok(format!("http:{}", mcp_http_canonical_origin(url)?)),
        McpTransport::Stdio { command, args, .. } => {
            validate_stdio_args(args)?;
            let cmd = command.trim();
            if cmd.is_empty() || cmd.len() > 256 || cmd.contains('\0') {
                return Err(DmcError::invalid_params(
                    "Stdio 命令不能为空且不能包含非法字符。",
                ));
            }
            let clean_args: Vec<&str> = args
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let encoded = serde_json::to_string(&(cmd, clean_args))?;
            Ok(format!("stdio:{encoded}"))
        }
    }
}

/// 校验并规范化 MCP 传输配置。
pub fn validate_transport(
    transport: McpTransport,
    secret_keys: Vec<String>,
) -> DmcResult<McpTransport> {
    match transport {
        McpTransport::Http { url, .. } => Ok(McpTransport::Http {
            url: validate_mcp_http_url(&url)?,
            header_keys: secret_keys,
        }),
        McpTransport::Stdio { command, args, .. } => {
            let cmd = command.trim().to_owned();
            if cmd.is_empty() || cmd.len() > 256 || cmd.contains('\0') {
                return Err(DmcError::invalid_params(
                    "Stdio 命令不能为空且不能包含非法字符。",
                ));
            }
            if args.len() > MAX_MCP_ARGS {
                return Err(DmcError::invalid_params(format!(
                    "Stdio 参数最多允许 {MAX_MCP_ARGS} 项。"
                )));
            }
            validate_stdio_args(&args)?;
            let clean_args: Vec<String> = args
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            Ok(McpTransport::Stdio {
                command: cmd,
                args: clean_args,
                env_keys: secret_keys,
            })
        }
    }
}

/// 合并新的敏感项输入与加密箱内旧值：留空沿用旧值，删除的键自动剔除。
pub fn merge_secret_entries(
    existing: &BTreeMap<String, String>,
    entries: Option<&[SecretEntryInput]>,
) -> DmcResult<BTreeMap<String, String>> {
    let Some(entries) = entries else {
        return Ok(existing.clone());
    };
    if entries.len() > MAX_SECRET_ENTRIES {
        return Err(DmcError::invalid_params(format!(
            "单服务器敏感配置项最多 {MAX_SECRET_ENTRIES} 条。"
        )));
    }
    let mut merged = BTreeMap::new();
    for item in entries {
        let key = item.key.trim();
        if key.is_empty() {
            continue;
        }
        if key.len() > 128
            || key
                .chars()
                .any(|c| c.is_control() || c == '\n' || c == '\r')
        {
            return Err(DmcError::invalid_params(format!(
                "请求头或环境变量名「{key}」包含非法字符。"
            )));
        }
        if let Some(raw) = item
            .value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            merged.insert(key.to_owned(), raw.to_owned());
        } else if let Some(prev) = existing.get(key) {
            merged.insert(key.to_owned(), prev.clone());
        }
    }
    Ok(merged)
}

/// 校验目标传输与已保存凭据的来源绑定：目的地变更时拒绝沿用旧密钥，要求重新提供或清空。
pub fn resolve_mcp_secrets_for_target(
    saved_record: Option<&McpServerRecord>,
    existing_secrets: &BTreeMap<String, String>,
    existing_binding: Option<&str>,
    target_transport: &McpTransport,
    entries: Option<&[SecretEntryInput]>,
) -> DmcResult<BTreeMap<String, String>> {
    let target_binding = mcp_transport_binding_key(target_transport)?;
    if existing_secrets.is_empty() {
        return merge_secret_entries(existing_secrets, entries);
    }
    let binding_matches = existing_binding == Some(target_binding.as_str())
        && saved_record.is_some_and(|rec| {
            mcp_transport_binding_key(&rec.transport).ok().as_deref()
                == Some(target_binding.as_str())
        });
    if binding_matches {
        return merge_secret_entries(existing_secrets, entries);
    }
    let attempts_reuse = match entries {
        None => true,
        Some(items) => items.iter().any(|item| {
            let key = item.key.trim();
            !key.is_empty()
                && item
                    .value
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
        }),
    };
    if attempts_reuse {
        return Err(DmcError::invalid_params(
            "MCP 服务目的地已变更或凭据来源无法确认，请为新目标重新填写密钥或移除旧密钥项。",
        ));
    }
    merge_secret_entries(&BTreeMap::new(), entries)
}

/// 构造返回前端的脱敏 MCP 服务器视图。
pub fn to_safe_mcp_view(record: &McpServerRecord, redactor: &Redactor) -> McpServerSafeView {
    let secret_keys = match &record.transport {
        McpTransport::Http { header_keys, .. } => header_keys.clone(),
        McpTransport::Stdio { env_keys, .. } => env_keys.clone(),
    };
    McpServerSafeView {
        id: record.id.clone(),
        name: record.name.clone(),
        description: record.description.clone(),
        enabled: record.enabled,
        transport: record.transport.clone(),
        read_only: record.read_only,
        discovered_tools: record.discovered_tools.clone(),
        tools_truncated: record.tools_truncated,
        last_status: record.last_status.clone(),
        last_error: record
            .last_error
            .as_deref()
            .map(|e| redactor.redact_for_exit(RedactionExit::ToolResult, e)),
        last_tested_at: record.last_tested_at,
        updated_at: record.updated_at,
        has_secrets: !secret_keys.is_empty(),
        secret_keys,
    }
}

/// 校验并构造规范化的 Skill 记录。
pub fn build_skill_record(
    id: String,
    name: String,
    description: String,
    enabled: bool,
    scope: SessionScope,
    triggers: Vec<String>,
    instructions: String,
) -> DmcResult<SkillRecord> {
    let id = validate_plugin_id(&id)?;
    let name = name.trim().to_owned();
    let instructions = instructions.trim().to_owned();
    if name.is_empty() || instructions.is_empty() {
        return Err(DmcError::invalid_params("Skill 名称与指令正文不能为空。"));
    }
    if instructions.len() > MAX_SKILL_BYTES {
        return Err(DmcError::invalid_params(format!(
            "单条 Skill 正文不能超过 {} KiB。",
            MAX_SKILL_BYTES / 1024
        )));
    }
    if let SessionScope::Instance { ref instance_id } = scope {
        validate_id(instance_id)?;
    }
    let clean_triggers: Vec<String> = triggers
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(16)
        .collect();
    Ok(SkillRecord {
        id,
        name,
        description: description.trim().to_owned(),
        enabled,
        scope,
        triggers: clean_triggers,
        instructions,
        updated_at: now(),
    })
}
